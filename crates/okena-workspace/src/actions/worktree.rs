//! Worktree lifecycle workspace actions
//!
//! Actions for creating, registering, discovering, and removing git
//! worktree projects, plus worktree-specific properties and ordering.

use crate::context::WorkspaceCx;
use crate::focus::FocusManager;
use crate::hooks;
use crate::persistence::HooksConfig;
use crate::state::{
    LayoutNode, MergedBranch, PendingWorktreeClose, ProjectData, WindowId, Workspace,
};
use okena_core::theme::FolderColor;
use okena_terminal::process_sweep;
use std::collections::{HashMap, HashSet};

/// A linked worktree found on disk, placed under the parent project it will
/// be tracked as a child of.
#[derive(Clone, Debug, PartialEq)]
pub struct DiscoveredWorktree {
    pub worktree_path: String,
    pub branch: String,
    /// The worktree's counterpart of the parent's path: the same subdirectory
    /// inside the checkout for a monorepo parent, else the checkout itself.
    pub project_path: String,
    main_repo_path: String,
}

impl DiscoveredWorktree {
    /// `git_root` is the parent project's repository root, as
    /// [`okena_git::resolve_git_root_and_subdir`] returns it; `subdir` is
    /// where the project sits inside the checkout: the parent's for a
    /// discovered worktree, the added path's for `project add`.
    pub fn new(
        worktree_path: &str,
        branch: &str,
        git_root: &std::path::Path,
        subdir: &std::path::Path,
    ) -> Self {
        Self {
            worktree_path: worktree_path.to_string(),
            branch: branch.to_string(),
            project_path: okena_git::repository::project_path_in_worktree(worktree_path, subdir),
            main_repo_path: git_root.to_string_lossy().into_owned(),
        }
    }
}

/// The linked checkout a project leaves on disk when its row is deleted,
/// resolved for the project's paths at one moment. Resolving reads the
/// repository, so the daemon does it before taking the workspace lock and
/// [`Self::is_current`] tells whether the project still has those paths.
#[derive(Clone, Debug)]
pub struct LinkedCheckout {
    project_path: String,
    recorded_checkout: Option<String>,
    root: Option<String>,
}

impl LinkedCheckout {
    pub fn resolve(project: &ProjectData) -> Self {
        let recorded_checkout = recorded_checkout(project);
        Self {
            root: linked_checkout_root(&project.path, recorded_checkout.as_deref()),
            project_path: project.path.clone(),
            recorded_checkout,
        }
    }

    pub fn is_current(&self, project: &ProjectData) -> bool {
        self.project_path == project.path && self.recorded_checkout == recorded_checkout(project)
    }

    /// The checkout root, or `None` when the project is not in a linked worktree.
    pub fn root(&self) -> Option<&str> {
        self.root.as_deref()
    }
}

fn recorded_checkout(project: &ProjectData) -> Option<String> {
    project
        .worktree_info
        .as_ref()
        .map(|metadata| metadata.worktree_path.clone())
}

/// Root of the linked worktree checkout a project lives in, if any: the
/// checkout a worktree row recorded, else the repository root of the project
/// path when that is a linked worktree. The second case covers a linked
/// worktree added as a plain project, and an older worktree row that never
/// recorded its checkout. Reads the repository from disk.
pub fn linked_checkout_root(project_path: &str, recorded_checkout: Option<&str>) -> Option<String> {
    if let Some(recorded) = recorded_checkout.filter(|recorded| !recorded.is_empty()) {
        return Some(recorded.to_string());
    }
    let root = okena_git::repository::get_repo_root(std::path::Path::new(project_path))?;
    root.join(".git")
        .is_file()
        .then(|| root.to_string_lossy().into_owned())
}

/// Captured inputs for a two-phase worktree removal. [`Workspace::begin_worktree_removal`]
/// snapshots everything the finalize step needs (branch, paths, hooks) BEFORE the
/// git worktree checkout is deleted, so the daemon can run the slow, blocking
/// `git worktree remove` off the command-loop thread and then
/// [`Workspace::finish_worktree_removal`] applies the state change from this
/// snapshot — the checkout is gone by then, so branch/paths can't be re-read.
#[derive(Clone)]
pub struct WorktreeRemovalPlan {
    pub project_id: String,
    root_project_id: String,
    /// The git worktree root to remove (may differ from project.path for monorepos).
    pub worktree_path: std::path::PathBuf,
    /// The main repo path — used for `git worktree prune` in the fast removal.
    pub main_repo_path: String,
    target: WorktreeRemovalTarget,
    branch: String,
    project_hooks: HooksConfig,
    project_name: String,
    /// The project's own path (the on_dirty-close hook's CWD), which for a
    /// monorepo worktree is a subdir inside `worktree_path`.
    project_path: String,
    folder_id: Option<String>,
    folder_name: Option<String>,
}

/// What a removal plan will actually delete.
#[derive(Clone)]
enum WorktreeRemovalTarget {
    /// A checkout Git still tracks. Deleted through Git, with its dirty-state
    /// safety intact.
    Linked(okena_git::VerifiedWorktree),
    /// A checkout Git no longer tracks, so no Git operation can reach it and no
    /// dirty-state check is possible. Only [`Workspace::begin_orphaned_worktree_removal`]
    /// builds this, and only for an explicit user-confirmed force-remove.
    Orphaned(okena_git::OrphanedWorktree),
}

/// Dirty state for a close decision, refusing rather than guessing.
///
/// The caller turns `true` into a force-remove, so "we could not read the
/// status" must not collapse into it — that is the one case where git's own
/// dirty refusal is the last thing standing.
fn close_dirty_state(project_path: &str) -> Result<bool, String> {
    match okena_git::uncommitted_changes(std::path::Path::new(project_path)) {
        okena_git::DirtyCheck::Known(dirty) => Ok(dirty),
        okena_git::DirtyCheck::NotRepo => Ok(false),
        okena_git::DirtyCheck::Unknown => Err(
            "could not determine whether the worktree has uncommitted changes; refusing to close it"
                .to_string(),
        ),
    }
}

impl WorktreeRemovalPlan {
    pub fn worktree_path(&self) -> &std::path::Path {
        &self.worktree_path
    }

    /// Whether this plan deletes a checkout Git no longer tracks.
    pub fn is_orphaned(&self) -> bool {
        matches!(self.target, WorktreeRemovalTarget::Orphaned(_))
    }

    /// Reject removal failures that can be known before runtimes are disturbed:
    /// a checkout that is not the planned one any more, and what Git refuses (a
    /// locked worktree always, a dirty checkout or one with submodules unless
    /// the caller passes force).
    pub fn preflight_remove(&self, force: bool) -> Result<(), String> {
        self.revalidate_target()
            .map_err(|error| error.to_string())?;
        // An orphan has no Git to consult about its state, and reaching this
        // plan already required an explicit force-remove.
        let WorktreeRemovalTarget::Linked(verified) = &self.target else {
            return Ok(());
        };
        if force {
            return Ok(());
        }
        match okena_git::uncommitted_changes(&self.worktree_path) {
            okena_git::DirtyCheck::Known(true) => {
                Err("worktree has uncommitted changes; pass force=true to remove it".to_string())
            }
            okena_git::DirtyCheck::Unknown => Err(
                "could not determine whether the worktree has uncommitted changes; refusing to remove it"
                    .to_string(),
            ),
            _ => verified
                .check_no_submodules()
                .map_err(|error| error.to_string()),
        }
    }

    /// Check that the checkout is still the one this plan was made for. Hooks
    /// that run for minutes sit between the plan and the removal, and the
    /// processes of whatever took its place are not ours to stop.
    fn revalidate_target(&self) -> okena_git::GitResult<()> {
        match &self.target {
            WorktreeRemovalTarget::Linked(verified) => {
                verified.revalidate()?;
                verified.check_unlocked()
            }
            WorktreeRemovalTarget::Orphaned(orphaned) => orphaned.revalidate(),
        }
    }

    /// Delete the checkout through Git (or outright for an orphan). Stops the
    /// processes still running inside it first ([`Self::kill_leftover_processes`],
    /// sparing `protected`), after re-checking what Git refuses and the
    /// checkout's identity, so a refused removal costs nothing.
    pub fn remove(
        &self,
        force: bool,
        protected: &process_sweep::ProtectedNames,
    ) -> Result<(), String> {
        self.preflight_remove(force)?;
        // Once more: the status walk above can take seconds.
        self.revalidate_target()
            .map_err(|error| error.to_string())?;
        self.kill_leftover_processes(protected);
        match &self.target {
            WorktreeRemovalTarget::Linked(verified) => okena_git::remove_worktree(verified, force),
            WorktreeRemovalTarget::Orphaned(orphaned) => {
                okena_git::remove_orphaned_worktree(orphaned)
            }
        }
        .map_err(|error| error.to_string())?;
        process_sweep::remember_removed_root(&self.worktree_path);
        Ok(())
    }

    /// Quarantine-rename and delete the checkout. Stops the processes still
    /// running inside it first (sparing `protected`), while it still has its
    /// own path: after the rename their cwd follows the checkout to
    /// `.okena-removing-<uuid>`. Refuses a locked worktree and a checkout
    /// that was replaced since the plan before it stops anything.
    pub fn remove_fast(
        &self,
        protected: &process_sweep::ProtectedNames,
    ) -> okena_git::GitResult<()> {
        self.revalidate_target()?;
        self.kill_leftover_processes(protected);
        match &self.target {
            WorktreeRemovalTarget::Linked(verified) => okena_git::remove_worktree_fast(verified),
            WorktreeRemovalTarget::Orphaned(orphaned) => {
                okena_git::remove_orphaned_worktree(orphaned)
            }
        }?;
        process_sweep::remember_removed_root(&self.worktree_path);
        Ok(())
    }

    /// Stop every process still running inside the checkout, except the ones
    /// `protected` names: dev servers a hook detached (`& disown`, reparented
    /// to launchd/init) escape Okena's terminal teardown, which walks process
    /// trees. Every removal route calls this after its terminal teardown and
    /// close hooks, on a blocking thread, before Git touches the checkout.
    /// Never fails the removal: an inspection error is logged and removal goes
    /// on. The removal routes record the checkout for the daemon's orphan
    /// sweep (`process_sweep::removed_roots`) once Git has removed it.
    fn kill_leftover_processes(&self, protected: &process_sweep::ProtectedNames) {
        let root = &self.worktree_path;
        let killed = match process_sweep::kill_processes_under(
            root,
            protected,
            process_sweep::KillOptions::default(),
        ) {
            Ok(killed) => killed,
            Err(error) => {
                log::warn!(
                    "[process-sweep] could not stop processes inside worktree {}: {error}",
                    root.display()
                );
                return;
            }
        };
        for process in &killed {
            if process.outcome == process_sweep::KillOutcome::Survived {
                log::warn!(
                    "[process-sweep] worktree {}: pid {} ({}) survived SIGKILL: {}",
                    root.display(),
                    process.pid,
                    process.name,
                    process.args
                );
            } else if process.outcome == process_sweep::KillOutcome::MovedAway {
                log::info!(
                    "[process-sweep] worktree {}: pid {} ({}) left it after SIGTERM, not killed: {}",
                    root.display(),
                    process.pid,
                    process.name,
                    process.args
                );
            } else if process.was_stopped() {
                log::info!(
                    "[process-sweep] worktree {}: stopped pid {} ({}, {:?}): {}",
                    root.display(),
                    process.pid,
                    process.name,
                    process.outcome,
                    process.args
                );
            }
        }
    }

    /// Run the `before_worktree_remove` hook (project overrides global)
    /// headless and synchronously, with the env and cwd the Close Worktree
    /// route gives it. `Err` (non-zero exit, timeout, spawn failure) means the
    /// removal must not go on. Skipped when the checkout no longer exists, as
    /// for a force-removed checkout someone already deleted: there is nothing
    /// left to clean up and no cwd to run in. When only a monorepo project's
    /// subdirectory is gone, the hook runs from the checkout root.
    pub fn fire_before_remove_headless(
        &self,
        global_hooks: &HooksConfig,
        monitor: Option<&okena_hooks::HookMonitor>,
    ) -> Result<(), String> {
        let project_path = if std::path::Path::new(&self.project_path).is_dir() {
            self.project_path.clone()
        } else if self.worktree_path.is_dir() {
            self.worktree_path.to_string_lossy().into_owned()
        } else {
            log::info!(
                "before_worktree_remove skipped for {}: {} is gone",
                self.project_name,
                self.worktree_path.display()
            );
            return Ok(());
        };
        hooks::fire_before_worktree_remove(
            &self.project_hooks,
            global_hooks,
            &self.project_id,
            &self.root_project_id,
            &self.project_name,
            &project_path,
            &self.branch,
            &self.main_repo_path,
            self.folder_id.as_deref(),
            self.folder_name.as_deref(),
            monitor,
            None,
        )
        .map(|_| ())
        .map_err(|error| format!("{}: {error}", okena_core::api::BEFORE_REMOVE_HOOK_FAILED))
    }

    /// Run the dirty-close safety hook before the checkout disappears.
    pub fn fire_on_dirty_close_headless(
        &self,
        global_hooks: &HooksConfig,
        monitor: Option<&okena_hooks::HookMonitor>,
    ) -> Result<(), String> {
        hooks::fire_on_dirty_worktree_close_headless(
            &self.project_hooks,
            global_hooks,
            &self.project_id,
            &self.project_name,
            &self.project_path,
            &self.branch,
            self.folder_id.as_deref(),
            self.folder_name.as_deref(),
            monitor,
        )
    }

    /// Complete close hooks while their checkout-backed working directory is valid.
    pub fn fire_close_hooks_headless(
        &self,
        global_hooks: &HooksConfig,
        monitor: Option<&okena_hooks::HookMonitor>,
    ) {
        if let Err(error) = hooks::fire_on_worktree_close_headless_sync(
            &self.project_hooks,
            &self.project_id,
            &self.project_name,
            &self.project_path,
            &self.branch,
            self.folder_id.as_deref(),
            self.folder_name.as_deref(),
            global_hooks,
            monitor,
        ) {
            log::warn!("on_worktree_close hook failed: {error}");
        }
        if let Err(error) = hooks::fire_on_project_close_headless_sync(
            &self.project_hooks,
            &self.project_id,
            &self.project_name,
            &self.project_path,
            self.folder_id.as_deref(),
            self.folder_name.as_deref(),
            global_hooks,
            monitor,
        ) {
            log::warn!("on_project_close hook failed: {error}");
        }
    }
}

/// Result of the worktree-close merge pipeline ([`close_worktree_merge_git`]).
/// The pipeline is pure git + headless hooks (no workspace access), so it can run
/// off the daemon reactor; the caller applies the workspace-side effects.
pub enum CloseWorktreeGitOutcome {
    /// Nothing failed; `merged` is `None` when no branch was merged.
    /// `did_stash` gates `force_remove`.
    Ok {
        did_stash: bool,
        merged: Option<MergedBranch>,
    },
    /// Rebase hit a conflict. The caller executes the deferred hook plan and
    /// registers its results before aborting the close with `error`.
    RebaseConflict {
        error: String,
        hook_plan: Option<hooks::HookActionPlan>,
    },
    /// A git step (or the `pre_merge` hook) failed; stash-pop recovery already ran.
    Err(String),
}

/// What a close fixed before a merge phase that ran off the reactor. Hooks ran
/// since, and any of them may have replaced the checkout or switched its branch.
pub struct FinishedMergePhase {
    /// The checkout the close was asked for; the removal refuses any other.
    pub checkout: okena_git::VerifiedWorktree,
    /// The branch that phase merged, the only one the close may delete.
    pub merged: Option<MergedBranch>,
    /// The phase's real stash outcome.
    pub did_stash: bool,
}

/// Restore a stash after a failed merge step (best-effort; a failed pop only warns).
fn stash_pop_recover(did_stash: bool, project_path: &str, branch: &str, step: &str) {
    if did_stash && let Err(pop_err) = okena_git::stash_pop(std::path::Path::new(project_path)) {
        log::warn!(
            "Failed to restore stashed changes for worktree '{}' at {} after {} failure: {}. Your changes remain in the git stash — run `git stash pop` in that worktree to recover them.",
            branch,
            project_path,
            step,
            pop_err
        );
    }
}

/// The parent checkout must already sit on the branch the merge targets — a
/// merge lands in whatever HEAD points at, so a parent on `develop` would take
/// the work while the pipeline pushes and cleans up `main`.
fn verify_merge_destination(main_repo_path: &str, default_branch: &str) -> Result<(), String> {
    match okena_git::get_current_branch(std::path::Path::new(main_repo_path)) {
        Some(current) if current == default_branch => Ok(()),
        Some(current) => Err(format!(
            "the checkout at {} is on '{}', not the merge target '{}'; refusing to merge",
            main_repo_path, current, default_branch
        )),
        None => Err(format!(
            "could not read the current branch of {}; refusing to merge into '{}'",
            main_repo_path, default_branch
        )),
    }
}

/// The worktree-close merge pipeline: stash → fetch → pre_merge hook → rebase →
/// merge → post_merge hook → push, with stash-pop recovery on any failing step.
/// Deleting the branch is not part of it — see [`delete_closed_worktree_branch`].
///
/// PURE: only git subprocesses + headless hooks (monitor, no PTY
/// runner), no `&mut Workspace` — so the daemon runs it on a blocking thread with
/// no lock held. `on_rebase_conflict` is resolved into a deferred plan for the
/// caller to execute and register on its reactor. Call only when merge is enabled.
#[allow(clippy::too_many_arguments)] // cohesive close-pipeline inputs
pub fn close_worktree_merge_git(
    stash_enabled: bool,
    fetch_enabled: bool,
    push_enabled: bool,
    project_id: &str,
    root_project_id: &str,
    project_name: &str,
    project_path: &str,
    branch: &str,
    default_branch: &str,
    main_repo_path: &str,
    project_hooks: &HooksConfig,
    global_hooks: &HooksConfig,
    folder_id: Option<&str>,
    folder_name: Option<&str>,
    monitor: Option<&okena_hooks::HookMonitor>,
) -> CloseWorktreeGitOutcome {
    use std::path::Path;
    let mut did_stash = false;

    // Refuse before anything is stashed, fetched or rebased.
    if let Err(e) = verify_merge_destination(main_repo_path, default_branch) {
        return CloseWorktreeGitOutcome::Err(e);
    }

    if stash_enabled {
        if let Err(e) = okena_git::stash_changes(Path::new(project_path)) {
            return CloseWorktreeGitOutcome::Err(format!("Stash failed: {}", e));
        }
        did_stash = true;
    }

    if fetch_enabled && let Err(e) = okena_git::fetch_all(Path::new(project_path)) {
        stash_pop_recover(did_stash, project_path, branch, "fetch");
        return CloseWorktreeGitOutcome::Err(format!("Fetch failed: {}", e));
    }

    // pre_merge hook (sync, headless — no PTY runner).
    if let Err(e) = hooks::fire_pre_merge(
        project_hooks,
        global_hooks,
        project_id,
        root_project_id,
        project_name,
        project_path,
        branch,
        default_branch,
        main_repo_path,
        folder_id,
        folder_name,
        monitor,
        None,
    ) {
        stash_pop_recover(did_stash, project_path, branch, "pre_merge hook");
        return CloseWorktreeGitOutcome::Err(format!("pre_merge hook failed: {}", e));
    }

    // `None` on a detached HEAD: `branch` is then a commit, nothing to delete later.
    let merged = okena_git::local_branch_tip(Path::new(project_path), branch)
        .ok()
        .map(|tip_before_rebase| MergedBranch {
            name: branch.to_string(),
            tip_before_rebase,
        });

    // Rebase; on conflict, defer the hook until the caller can register any PTY
    // results before yielding back to its event loop.
    if let Err(e) = okena_git::rebase_onto(Path::new(project_path), default_branch) {
        let error_msg = e.to_string();
        let hook_plan = hooks::plan_on_rebase_conflict(
            project_hooks,
            global_hooks,
            project_id,
            root_project_id,
            project_name,
            project_path,
            branch,
            default_branch,
            main_repo_path,
            &error_msg,
            folder_id,
            folder_name,
        );
        stash_pop_recover(did_stash, project_path, branch, "rebase");
        return CloseWorktreeGitOutcome::RebaseConflict {
            error: format!("Rebase failed: {}", e),
            hook_plan,
        };
    }

    // Re-check: a hook, or anything else holding the repo, may have moved HEAD.
    if let Err(e) = verify_merge_destination(main_repo_path, default_branch) {
        stash_pop_recover(did_stash, project_path, branch, "merge destination check");
        return CloseWorktreeGitOutcome::Err(e);
    }

    // Merge the worktree branch into the parent checkout, keeping a merge commit.
    if let Err(e) = okena_git::merge_branch(Path::new(main_repo_path), branch, true) {
        stash_pop_recover(did_stash, project_path, branch, "merge");
        return CloseWorktreeGitOutcome::Err(format!("Merge failed: {}", e));
    }

    // Finish before teardown: a PTY would have no durable owner, while a
    // detached headless process could lose its worktree CWD during removal.
    let _ = hooks::fire_post_merge_headless_sync(
        project_hooks,
        global_hooks,
        project_id,
        project_name,
        project_path,
        branch,
        default_branch,
        main_repo_path,
        folder_id,
        folder_name,
        monitor,
    );

    if push_enabled
        && let Err(e) = okena_git::push_branch(Path::new(main_repo_path), default_branch)
    {
        log::warn!("Push failed (continuing): {}", e);
    }

    CloseWorktreeGitOutcome::Ok { did_stash, merged }
}

/// Delete a closed worktree's branch, local and remote.
///
/// Only ever call this once the checkout is gone: `git branch -d` refuses a
/// branch a worktree still holds. Returns what survived so the caller can tell
/// the user the branch outlived the close they asked it to end.
///
/// Deletes neither when a hook committed to the branch after its merge: `git
/// branch -d` would accept that once pushed.
pub fn delete_closed_worktree_branch(
    main_repo_path: &str,
    branch: &MergedBranch,
) -> Result<(), String> {
    let repo = std::path::Path::new(main_repo_path);
    match okena_git::is_branch_merged(repo, &branch.name) {
        Ok(true) => {}
        Ok(false) => {
            return Err(format!(
                "local: it has commits that are not merged into the branch checked out at {main_repo_path}"
            ));
        }
        Err(e) => return Err(format!("local: could not tell whether it is merged: {e}")),
    }
    let mut survived = Vec::new();

    // Remote first: `git branch -d` refuses a rebased branch while its upstream
    // still holds the commits from before the rebase.
    if let Err(e) = delete_merged_remote_branch(repo, branch) {
        log::warn!("Remote branch kept (continuing): {}", e);
        survived.push(format!("remote: {e}"));
    }
    if let Err(e) = okena_git::delete_local_branch(repo, &branch.name) {
        log::warn!("Delete local branch failed (continuing): {}", e);
        survived.push(format!("local: {e}"));
    }

    if survived.is_empty() {
        Ok(())
    } else {
        Err(survived.join("; "))
    }
}

/// Delete the branch on origin unless it holds a commit that was not merged:
/// nothing else may refer to what a colleague pushed there.
fn delete_merged_remote_branch(
    repo: &std::path::Path,
    branch: &MergedBranch,
) -> Result<(), String> {
    let name = &branch.name;
    let Some(tip) = okena_git::remote_branch_tip(repo, name)
        .map_err(|e| format!("kept, could not check origin/{name}: {e}"))?
    else {
        return Ok(());
    };
    // An error means the commit was never fetched, so it was not merged either.
    let contains_tip = |merged| okena_git::is_ancestor(repo, &tip, merged).unwrap_or(false);
    // A hook may have pushed the rebased branch, which only HEAD contains.
    if !contains_tip("HEAD") {
        if !contains_tip(&branch.tip_before_rebase) {
            return Err(format!(
                "kept, origin/{name} has commits that were not merged"
            ));
        }
        // The rebase drops merge commits, with any change made in them.
        if okena_git::has_merge_commits_outside(repo, &tip, "HEAD")
            .map_err(|e| format!("kept, could not check origin/{name}: {e}"))?
        {
            return Err(format!(
                "kept, origin/{name} has a merge commit that the rebase left out"
            ));
        }
    }
    okena_git::delete_remote_branch(repo, name, &tip).map_err(|e| {
        let error = e.to_string();
        if error.contains("stale info") {
            format!("origin/{name} changed during the close, so it was not deleted")
        } else {
            format!("kept, {error}")
        }
    })
}

/// `error` of a close that was refused after its merge phase, from where nothing
/// pops the stash any more.
pub fn with_stash_hint(error: String, did_stash: bool) -> String {
    if did_stash {
        format!("{error}; your uncommitted changes are in `git stash list`")
    } else {
        error
    }
}

/// Warning, not error: the close itself succeeded, only the branch is left.
pub fn surviving_branch_toast(branch: &str, error: &str) -> okena_state::Toast {
    okena_state::Toast::warning(format!("Branch '{branch}' was not deleted")).with_detail(error)
}

fn report_surviving_branch(branch: &str, error: &str, cx: &mut impl WorkspaceCx) {
    if let Some(monitor) = cx.hook_monitor() {
        monitor.push_toast(surviving_branch_toast(branch, error));
    }
}

impl Workspace {
    /// Toggle visibility for a single worktree (no propagation to children).
    ///
    /// Delegates to `Workspace::toggle_hidden(window_id, ...)`, which flips
    /// membership in the targeted window's `hidden_project_ids` and bumps
    /// `data_version` so the auto-save observer triggers. Per the multi-window
    /// viewport model, hidden state IS persisted -- the bump is unconditional,
    /// even for ids that do not currently match a project. Unknown extra ids
    /// are a silent no-op (close-race contract inherited from `toggle_hidden`).
    pub fn toggle_worktree_visibility(
        &mut self,
        window_id: WindowId,
        project_id: &str,
        cx: &mut impl WorkspaceCx,
    ) {
        self.toggle_hidden(window_id, project_id, cx);
    }

    /// Set or clear the color override for a worktree project
    pub fn set_worktree_color_override(
        &mut self,
        project_id: &str,
        color: Option<FolderColor>,
        cx: &mut impl WorkspaceCx,
    ) {
        self.with_project(project_id, cx, |project| {
            if let Some(ref mut wt) = project.worktree_info {
                wt.color_override = color;
                true
            } else {
                false
            }
        });
    }

    /// Reorder a worktree within its parent's worktree_ids list
    pub fn reorder_worktree(
        &mut self,
        parent_id: &str,
        worktree_id: &str,
        new_index: usize,
        cx: &mut impl WorkspaceCx,
    ) {
        if let Some(parent) = self.data.projects.iter_mut().find(|p| p.id == parent_id)
            && let Some(current_index) = parent.worktree_ids.iter().position(|id| id == worktree_id)
        {
            let id = parent.worktree_ids.remove(current_index);
            let target = if new_index > current_index {
                new_index.saturating_sub(1)
            } else {
                new_index
            };
            let target = target.min(parent.worktree_ids.len());
            parent.worktree_ids.insert(target, id);
            self.notify_data(cx);
        }
    }

    /// Create a worktree project from an existing project.
    /// `repo_path` is the git repository root to create the worktree from.
    /// Returns the new project ID on success.
    ///
    /// This is a synchronous/blocking operation (calls `git worktree add`).
    /// For non-blocking creation, use `register_worktree_project` after
    /// creating the git worktree on a background thread.
    ///
    /// `window_id` identifies the spawning window for the multi-window
    /// new-project visibility rule (PRD user story 14): the new worktree
    /// project is visible in the spawning window only and hidden in every
    /// other window via `data.add_project_hide_in_other_windows` after
    /// the project is pushed. Threaded through to
    /// `register_worktree_project` -> `register_worktree_project_inner`.
    // Worktree identity is described by several cohesive path/branch params;
    // a param struct would add indirection without grouping anything reusable.
    #[allow(clippy::too_many_arguments)]
    pub fn create_worktree_project(
        &mut self,
        parent_project_id: &str,
        branch: &str,
        repo_path: &std::path::Path,
        worktree_path: &str,
        project_path: &str,
        create_branch: bool,
        global_hooks: &HooksConfig,
        window_id: WindowId,
        cx: &mut impl WorkspaceCx,
    ) -> Result<String, String> {
        // Create the git worktree at the repo-level target path
        let target = std::path::PathBuf::from(worktree_path);
        self.ensure_worktree_target_claim_allowed(&target)?;
        self.ensure_project_path_claim_allowed(std::path::Path::new(project_path))?;
        okena_git::create_worktree(repo_path, branch, &target, create_branch).map_err(
            |e| match &e {
                okena_git::GitError::WorktreeExists { path } => {
                    format!(
                        "Directory '{}' is already an active worktree",
                        path.display()
                    )
                }
                other => other.to_string(),
            },
        )?;

        // Register in workspace state
        self.register_worktree_project(
            parent_project_id,
            branch,
            repo_path,
            worktree_path,
            project_path,
            global_hooks,
            window_id,
            cx,
        )
    }

    /// Register a worktree project in workspace state.
    /// When `fire_hooks` is true the worktree must already exist on disk
    /// (hooks may cd into the project path). Pass `false` to defer hooks
    /// and call `fire_worktree_hooks` after the directory is ready.
    /// Returns the new project ID on success.
    ///
    /// `window_id` identifies the spawning window for the multi-window
    /// new-project visibility rule (PRD user story 14). See
    /// `create_worktree_project` for details.
    #[allow(clippy::too_many_arguments)] // cohesive worktree path/branch params
    pub fn register_worktree_project(
        &mut self,
        parent_project_id: &str,
        branch: &str,
        repo_path: &std::path::Path,
        worktree_path: &str,
        project_path: &str,
        global_hooks: &HooksConfig,
        window_id: WindowId,
        cx: &mut impl WorkspaceCx,
    ) -> Result<String, String> {
        self.register_worktree_project_inner(
            parent_project_id,
            branch,
            repo_path,
            worktree_path,
            project_path,
            true,
            global_hooks,
            window_id,
            cx,
        )
    }

    /// Same as `register_worktree_project` but defers on_worktree_create hooks.
    /// Call `fire_worktree_hooks` once the worktree directory exists on disk.
    ///
    /// `window_id` identifies the spawning window for the multi-window
    /// new-project visibility rule (PRD user story 14). See
    /// `create_worktree_project` for details.
    #[allow(clippy::too_many_arguments)] // cohesive worktree path/branch params
    pub fn register_worktree_project_deferred_hooks(
        &mut self,
        parent_project_id: &str,
        branch: &str,
        repo_path: &std::path::Path,
        worktree_path: &str,
        project_path: &str,
        global_hooks: &HooksConfig,
        window_id: WindowId,
        cx: &mut impl WorkspaceCx,
    ) -> Result<String, String> {
        self.register_worktree_project_inner(
            parent_project_id,
            branch,
            repo_path,
            worktree_path,
            project_path,
            false,
            global_hooks,
            window_id,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)] // cohesive worktree path/branch params
    fn register_worktree_project_inner(
        &mut self,
        parent_project_id: &str,
        branch: &str,
        repo_path: &std::path::Path,
        worktree_path: &str,
        project_path: &str,
        fire_hooks: bool,
        global_hooks: &HooksConfig,
        window_id: WindowId,
        cx: &mut impl WorkspaceCx,
    ) -> Result<String, String> {
        self.ensure_worktree_target_claim_allowed(std::path::Path::new(worktree_path))?;
        self.ensure_project_path_claim_allowed(std::path::Path::new(project_path))?;

        // Dedupe: refuse to register a second worktree row at a path some
        // project already occupies. Two CreateWorktree requests for the same
        // branch (a double-click or an agent retry) compute the SAME
        // deterministic target path; without this both register a row and both
        // run `git worktree add` against that one path concurrently, and the
        // loser's failure cleanup can delete the winner's live checkout. Mirrors
        // add_discovered_worktree's path dedupe.
        let project_identity = Self::physical_path_identity(std::path::Path::new(project_path));
        let worktree_identity = Self::physical_path_identity(std::path::Path::new(worktree_path));
        if self.data.projects.iter().any(|project| {
            let existing = Self::physical_path_identity(std::path::Path::new(&project.path));
            existing == project_identity || existing == worktree_identity
        }) {
            return Err(format!("A worktree for '{branch}' already exists"));
        }

        // Get parent project info
        let parent = self
            .project(parent_project_id)
            .ok_or_else(|| "Parent project not found".to_string())?;

        let parent_layout = parent.layout.clone();
        let parent_hooks = parent.hooks.clone();
        let parent_color = parent.folder_color;

        // Create new project with cloned layout (or new terminal if parent has no layout)
        let id = uuid::Uuid::new_v4().to_string();
        let project_name = branch.to_string();

        let new_layout = parent_layout.as_ref().map(|l| l.clone_structure());

        let project = ProjectData {
            id: id.clone(),
            name: project_name,
            path: project_path.to_string(),
            // When hooks are deferred the worktree directory doesn't exist yet,
            // so use None (no terminals spawned until creation finishes). Otherwise
            // clone the parent's structure; if the parent has NO layout, still seed
            // a single terminal so the new worktree opens with an initial shell
            // instead of an empty project (matches the deferred `fire_worktree_hooks`
            // path). `spawn_uninitialized_terminals` materializes the seeded slot.
            layout: if fire_hooks {
                new_layout.or_else(|| Some(crate::state::LayoutNode::new_terminal()))
            } else {
                None
            },
            terminal_names: HashMap::new(),
            status: None,
            hidden_terminals: HashMap::new(),
            worktree_info: Some(crate::state::WorktreeMetadata {
                parent_project_id: parent_project_id.to_string(),
                color_override: None,
                custom_name: false,
                main_repo_path: repo_path.to_string_lossy().into_owned(),
                worktree_path: worktree_path.to_string(),
                branch_name: branch.to_string(),
            }),
            worktree_ids: Vec::new(),
            folder_color: parent_color,
            hooks: parent_hooks,
            connection_id: None,
            service_terminals: HashMap::new(),
            agent_sessions: HashMap::new(),
            default_shell: None,
            hook_terminals: HashMap::new(),
            pinned: false,
            last_activity_at: None,
            // Set by the caller via mark_creating_project when this is an
            // optimistic (deferred-hooks) create still awaiting its checkout.
            is_creating: false,
            is_closing: false,
            creating_progress: None,
        };

        let new_project_hooks = project.hooks.clone();
        let new_project_name = project.name.clone();
        self.data.projects.push(project);

        // Add to parent's worktree_ids (not project_order)
        if let Some(parent) = self
            .data
            .projects
            .iter_mut()
            .find(|p| p.id == parent_project_id)
        {
            parent.worktree_ids.push(id.clone());
        }

        // Multi-window new-project visibility rule (PRD user story 14):
        // worktree children inherit the rule for the window the worktree
        // was created from -- visible in the spawning window only, hidden
        // in every other window. Single-window users (zero extras) see no
        // behavior change since the rule degenerates to a no-op.
        self.data.add_project_hide_in_other_windows(&id, window_id);

        self.notify_data(cx);

        if fire_hooks {
            let folder = self.folder_for_project_or_parent(&id);
            let folder_id = folder.map(|f| f.id.as_str());
            let folder_name = folder.map(|f| f.name.as_str());
            let runner = cx.hook_runner();
            let monitor = cx.hook_monitor();
            let hook_results = hooks::fire_on_worktree_create(
                &new_project_hooks,
                &id,
                parent_project_id,
                &new_project_name,
                project_path,
                branch,
                folder_id,
                folder_name,
                global_hooks,
                runner.as_ref(),
                monitor.as_ref(),
            );
            self.register_hook_results(hook_results, cx);
        }

        Ok(id)
    }

    /// Start a worktree whose terminals have not spawned yet with one terminal
    /// instead of its parent's layout.
    pub fn use_single_terminal_layout(&mut self, project_id: &str) {
        if let Some(project) = self.data.projects.iter_mut().find(|p| p.id == project_id) {
            project.layout = Some(crate::state::LayoutNode::new_terminal());
        }
    }

    /// Name the first terminal of a project's layout (depth-first), once its
    /// terminals have ids. Returns that terminal's id.
    pub fn name_first_terminal(
        &mut self,
        project_id: &str,
        name: String,
        cx: &mut impl WorkspaceCx,
    ) -> Option<String> {
        let terminal_id = self
            .project(project_id)?
            .layout
            .as_ref()?
            .collect_terminal_ids()
            .into_iter()
            .next()?;
        self.rename_terminal(project_id, &terminal_id, name, cx);
        Some(terminal_id)
    }

    /// Finalize a deferred worktree: set the layout from the parent and fire hooks.
    /// Called once the worktree directory exists on disk.
    pub fn fire_worktree_hooks(
        &mut self,
        project_id: &str,
        global_hooks: &HooksConfig,
        cx: &mut impl WorkspaceCx,
    ) {
        let Some(project) = self.project(project_id) else {
            return;
        };
        let hooks_config = project.hooks.clone();
        let root_project_id = project.root_project_id().to_owned();
        let name = project.name.clone();
        let path = project.path.clone();
        // Read branch from git at runtime, falling back to project name
        let branch = okena_git::repository::get_current_branch(std::path::Path::new(&path))
            .unwrap_or_else(|| name.clone());

        // If layout is still None (deferred creation), clone it from the parent
        if project.layout.is_none() {
            let parent_layout = project
                .worktree_info
                .as_ref()
                .and_then(|wt| self.project(&wt.parent_project_id))
                .and_then(|p| p.layout.as_ref())
                .map(|l| l.clone_structure());
            let layout = parent_layout.or_else(|| Some(crate::state::LayoutNode::new_terminal()));
            if let Some(p) = self.data.projects.iter_mut().find(|p| p.id == project_id) {
                p.layout = layout;
            }
        }

        let folder = self.folder_for_project_or_parent(project_id);
        let folder_id = folder.map(|f| f.id.as_str());
        let folder_name = folder.map(|f| f.name.as_str());
        let runner = cx.hook_runner();
        let monitor = cx.hook_monitor();
        let hook_results = hooks::fire_on_worktree_create(
            &hooks_config,
            project_id,
            &root_project_id,
            &name,
            &path,
            &branch,
            folder_id,
            folder_name,
            global_hooks,
            runner.as_ref(),
            monitor.as_ref(),
        );
        self.register_hook_results(hook_results, cx);
    }

    /// Add a worktree project discovered by the periodic sync watcher.
    /// Does NOT fire hooks (the worktree was created outside Okena).
    /// Returns the new project ID, or an error if already tracked or reserved.
    ///
    /// `window_id` identifies the spawning window for the multi-window
    /// new-project visibility rule (PRD user story 14): the discovered
    /// worktree becomes visible in the spawning window only, hidden in
    /// every other window. The user explicitly clicks to add the
    /// discovery from a sidebar in a window, so the click site IS the
    /// opt-in -- mirroring the user-initiated add path. Single-window
    /// users (zero extras) see the prior "default hidden" behavior since
    /// `WindowId::Main` with no extras degenerates to a no-op.
    pub fn add_discovered_worktree(
        &mut self,
        wt_path: &str,
        branch: &str,
        parent_id: &str,
        window_id: WindowId,
    ) -> Result<String, String> {
        let parent_path = self
            .project(parent_id)
            .map(|p| p.path.clone())
            .ok_or_else(|| "Parent project not found".to_string())?;
        let (git_root, subdir) =
            okena_git::resolve_git_root_and_subdir(std::path::Path::new(&parent_path));
        let found = DiscoveredWorktree::new(wt_path, branch, &git_root, &subdir);
        self.add_found_worktree(found, parent_id, window_id)
    }

    /// Add `found` under `parent_id` with a terminal, after checking it
    /// against path claims and existing projects. Fires no hooks.
    pub fn add_found_worktree(
        &mut self,
        found: DiscoveredWorktree,
        parent_id: &str,
        window_id: WindowId,
    ) -> Result<String, String> {
        if self.project(parent_id).is_none() {
            return Err("Parent project not found".to_string());
        }
        let wt_path = std::path::Path::new(&found.worktree_path);
        let project_path = std::path::Path::new(&found.project_path);
        self.ensure_worktree_target_claim_allowed(wt_path)?;
        self.ensure_project_path_claim_allowed(project_path)?;

        let project_identity = Self::physical_path_identity(project_path);
        let worktree_identity = Self::physical_path_identity(wt_path);
        if self.data.projects.iter().any(|project| {
            let existing = Self::physical_path_identity(std::path::Path::new(&project.path));
            existing == project_identity || existing == worktree_identity
        }) {
            return Err(format!("A worktree for '{}' already exists", found.branch));
        }

        Ok(self.insert_discovered_worktree(found, parent_id, window_id, true))
    }

    /// Add the row for a discovered worktree the caller has already checked
    /// against path claims and existing projects. Reads nothing from disk.
    ///
    /// `with_terminal` false adds the row as a bookmark with no layout: it
    /// shows the Start Terminal button instead of a pane waiting for a PTY.
    pub fn insert_discovered_worktree(
        &mut self,
        found: DiscoveredWorktree,
        parent_id: &str,
        window_id: WindowId,
        with_terminal: bool,
    ) -> String {
        let dir_name = std::path::Path::new(&found.worktree_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("worktree");
        let project_name = format!("{} ({})", dir_name, found.branch);
        let id = uuid::Uuid::new_v4().to_string();

        let project = ProjectData {
            id: id.clone(),
            name: project_name,
            path: found.project_path,
            layout: with_terminal.then(LayoutNode::new_terminal),
            terminal_names: HashMap::new(),
            status: None,
            hidden_terminals: HashMap::new(),
            worktree_info: Some(crate::state::WorktreeMetadata {
                parent_project_id: parent_id.to_string(),
                color_override: None,
                custom_name: false,
                main_repo_path: found.main_repo_path,
                worktree_path: found.worktree_path,
                branch_name: found.branch,
            }),
            worktree_ids: Vec::new(),
            default_shell: None,
            folder_color: FolderColor::default(),
            hooks: HooksConfig::default(),
            connection_id: None,
            service_terminals: HashMap::new(),
            agent_sessions: HashMap::new(),
            hook_terminals: HashMap::new(),
            pinned: false,
            last_activity_at: None,
            is_creating: false,
            is_closing: false,
            creating_progress: None,
        };

        // Multi-window new-project visibility rule (PRD user story 14):
        // visible in the spawning window only, hidden in every other
        // window. Replaces the prior unconditional "hide in main only"
        // semantic which left discovered worktrees visible in extras --
        // a stale-default that broke per-window curation. Single-window
        // users see no behavior change for `WindowId::Main` since the
        // helper degenerates to a no-op when no extras exist.
        self.data.add_project_hide_in_other_windows(&id, window_id);

        // Insert after parent in project_order
        self.data.projects.push(project);
        if let Some(parent_index) = self
            .data
            .project_order
            .iter()
            .position(|pid| pid == parent_id)
        {
            self.data.project_order.insert(parent_index + 1, id.clone());
        } else {
            self.data.project_order.push(id.clone());
        }
        // Note: caller is responsible for calling notify_data
        id
    }

    /// Add a worktree project ID to its parent's worktree_ids list (deduped).
    /// Also removes the worktree from project_order since it lives under its parent now.
    pub fn add_to_worktree_ids(&mut self, parent_id: &str, worktree_id: &str) {
        if let Some(parent) = self.data.projects.iter_mut().find(|p| p.id == parent_id)
            && !parent.worktree_ids.iter().any(|id| id == worktree_id)
        {
            parent.worktree_ids.push(worktree_id.to_string());
        }
        // Worktrees in worktree_ids don't belong in project_order
        self.data.project_order.retain(|id| id != worktree_id);
        // Also remove from any folder's project_ids
        for folder in &mut self.data.folders {
            folder.project_ids.retain(|id| id != worktree_id);
        }
    }

    /// Remove a stale worktree project whose directory no longer exists, and
    /// queue its terminals for killing as `delete_project` does.
    /// Does NOT fire hooks or call git worktree remove (the directory is already gone).
    pub fn remove_stale_worktree(&mut self, project_id: &str, cx: &mut impl WorkspaceCx) {
        // Skip projects that are being actively managed (hook running, being created, etc.)
        if self.lifecycle.is_closing(project_id) || self.lifecycle.is_creating(project_id) {
            return;
        }

        // Only remove if it's actually a worktree project
        let is_worktree = self
            .data
            .projects
            .iter()
            .any(|p| p.id == project_id && p.worktree_info.is_some());
        if !is_worktree {
            return;
        }

        self.queue_project_terminal_kills(project_id, cx);
        self.data.projects.retain(|p| p.id != project_id);
        self.data.project_order.retain(|id| id != project_id);
        for folder in &mut self.data.folders {
            folder.project_ids.retain(|id| id != project_id);
        }
        // Scrub the child id from its parent's worktree_ids, or the sidebar keeps
        // a dangling phantom child (both for externally-deleted worktrees and the
        // optimistic-create rollback path). `delete_project` already does this; a
        // stale removal must too.
        for parent in &mut self.data.projects {
            parent.worktree_ids.retain(|id| id != project_id);
        }
        // Scrub the worktree id from every window's per-project storage
        // (hidden set + widths map on main + every extra). Same fan-out as
        // the primary `delete_project` path.
        self.data.delete_project_scrub_all_windows(project_id);
        // Note: caller is responsible for calling notify_data and draining
        // the queued terminal kills.
    }

    /// Gather the data needed for quick worktree creation without blocking.
    /// Returns (parent_path, main_repo_path) or None if parent not found.
    pub fn prepare_quick_create(
        &self,
        parent_project_id: &str,
    ) -> Option<(String, Option<String>)> {
        let parent = self.project(parent_project_id)?;
        let main_repo = self.worktree_parent_path(parent_project_id);
        Some((parent.path.clone(), main_repo))
    }

    /// Remove a worktree project and its git worktree (synchronous). Fires the
    /// `on_worktree_close` hook, runs `git worktree remove`, then finalizes state.
    /// Single entry point for in-process / GUI / test callers; the daemon splits
    /// it via [`begin_worktree_removal`](Self::begin_worktree_removal) + an
    /// off-reactor `git worktree remove` + [`finish_worktree_removal`](Self::finish_worktree_removal)
    /// so the (slow, blocking) git call doesn't stall the command loop.
    pub fn remove_worktree_project(
        &mut self,
        focus_manager: &mut FocusManager,
        project_id: &str,
        force: bool,
        global_hooks: &HooksConfig,
        protected: &process_sweep::ProtectedNames,
        cx: &mut impl WorkspaceCx,
    ) -> Result<(), String> {
        let plan = self.begin_worktree_removal(project_id, global_hooks, cx)?;
        self.run_worktree_removal(focus_manager, &plan, force, global_hooks, protected, cx)
    }

    fn run_worktree_removal(
        &mut self,
        focus_manager: &mut FocusManager,
        plan: &WorktreeRemovalPlan,
        force: bool,
        global_hooks: &HooksConfig,
        protected: &process_sweep::ProtectedNames,
        cx: &mut impl WorkspaceCx,
    ) -> Result<(), String> {
        let monitor = cx.hook_monitor();
        plan.fire_close_hooks_headless(global_hooks, monitor.as_ref());
        plan.remove(force, protected)?;
        self.finish_worktree_removal(focus_manager, plan, global_hooks, cx);
        Ok(())
    }

    /// Force-remove a worktree project whose checkout Git no longer tracks
    /// (synchronous). The destructive counterpart to
    /// [`remove_worktree_project`](Self::remove_worktree_project) for the one
    /// case that has no working removal path: it deletes the directory outright
    /// with no dirty-state check, because Git cannot run one on a checkout it
    /// does not recognize. Only call it on explicit user confirmation.
    pub fn force_remove_worktree_project(
        &mut self,
        focus_manager: &mut FocusManager,
        project_id: &str,
        global_hooks: &HooksConfig,
        protected: &process_sweep::ProtectedNames,
        cx: &mut impl WorkspaceCx,
    ) -> Result<(), String> {
        let plan = self.begin_orphaned_worktree_removal(project_id)?;
        let monitor = cx.hook_monitor();
        plan.fire_close_hooks_headless(global_hooks, monitor.as_ref());
        plan.remove(true, protected)?;
        self.finish_worktree_removal(focus_manager, &plan, global_hooks, cx);
        Ok(())
    }

    /// Phase 1 of worktree removal: validate and snapshot the inputs the
    /// off-reactor close hooks and finalize step need. Returns the plan; the
    /// caller completes its close hooks, runs `git worktree remove`, and calls
    /// [`finish_worktree_removal`](Self::finish_worktree_removal).
    pub fn begin_worktree_removal(
        &mut self,
        project_id: &str,
        _global_hooks: &HooksConfig,
        _cx: &mut impl WorkspaceCx,
    ) -> Result<WorktreeRemovalPlan, String> {
        self.ensure_worktree_removal_entry_allowed(project_id)?;
        // A close decided about the checkout before its hook ran; it must not
        // remove whatever the hook left at the path.
        if let Some(checkout) = self.lifecycle.take_closing_checkout(project_id) {
            return self.begin_worktree_removal_of(project_id, checkout);
        }
        // For monorepos the project path is a subdirectory inside the checkout;
        // resolve the actual worktree root so `git worktree remove` gets it right.
        let verified = self.verified_worktree(project_id)?;
        let root = verified.checkout_path().to_path_buf();
        self.plan_worktree_removal(project_id, root, WorktreeRemovalTarget::Linked(verified))
    }

    /// [`begin_worktree_removal`](Self::begin_worktree_removal) for a checkout
    /// verified earlier: refuses when the project's path holds another one now.
    pub fn begin_worktree_removal_of(
        &mut self,
        project_id: &str,
        checkout: okena_git::VerifiedWorktree,
    ) -> Result<WorktreeRemovalPlan, String> {
        self.ensure_worktree_removal_entry_allowed(project_id)?;
        self.verified_worktree(project_id)?;
        checkout.revalidate().map_err(|error| error.to_string())?;
        let root = checkout.checkout_path().to_path_buf();
        self.plan_worktree_removal(project_id, root, WorktreeRemovalTarget::Linked(checkout))
    }

    /// Phase 1 for a worktree Git no longer tracks — its metadata entry was
    /// pruned while the checkout survived, so [`begin_worktree_removal`](Self::begin_worktree_removal)
    /// cannot produce a plan for it and the user has no way to close the row.
    ///
    /// The resulting plan deletes the directory outright, so this is reachable
    /// only from the explicit force-remove action. Verification still proves the
    /// checkout belonged to this project's parent repo, and the claim check
    /// still proves no other project lives under it.
    pub fn begin_orphaned_worktree_removal(
        &mut self,
        project_id: &str,
    ) -> Result<WorktreeRemovalPlan, String> {
        self.ensure_worktree_removal_entry_allowed(project_id)?;
        let orphaned = self.orphaned_worktree(project_id)?;
        let root = orphaned.checkout_path().to_path_buf();
        self.plan_worktree_removal(project_id, root, WorktreeRemovalTarget::Orphaned(orphaned))
    }

    /// The checks every removal route must clear before any git work runs.
    ///
    /// Rejects removal while the worktree is still being created: the optimistic
    /// create registers the row (worktree_info set) and returns before its
    /// background `git worktree add` finishes, so removing now would race the
    /// in-flight checkout and strand an orphaned, git-registered worktree with
    /// no workspace row. Mirrors the `is_creating` guard in `remove_stale_worktree`.
    fn ensure_worktree_removal_entry_allowed(&self, project_id: &str) -> Result<(), String> {
        if self.lifecycle.is_creating(project_id) {
            return Err("worktree is still being created".to_string());
        }
        let project = self
            .project(project_id)
            .ok_or_else(|| "Project not found".to_string())?;
        if project.worktree_info.is_none() {
            return Err("Not a worktree project".to_string());
        }
        Ok(())
    }

    /// Shared phase-1 body: the claim check and the pre-removal snapshot both
    /// removal modes need, once the caller has resolved what will be deleted.
    fn plan_worktree_removal(
        &mut self,
        project_id: &str,
        worktree_path: std::path::PathBuf,
        target: WorktreeRemovalTarget,
    ) -> Result<WorktreeRemovalPlan, String> {
        let project = self
            .project(project_id)
            .ok_or_else(|| "Project not found".to_string())?;

        self.ensure_worktree_root_exclusively_owned(project_id, &worktree_path)?;

        // Snapshot everything BEFORE removal, while the project is still in state
        // and its checkout exists on disk (git worktree remove deletes it).
        let folder = self.folder_for_project_or_parent(project_id);
        let folder_id = folder.map(|f| f.id.clone());
        let folder_name = folder.map(|f| f.name.clone());
        let project_hooks = project.hooks.clone();
        let root_project_id = project.root_project_id().to_owned();
        let project_name = project.name.clone();
        let project_path = project.path.clone();
        let main_repo_path = self.worktree_parent_path(project_id).unwrap_or_default();
        let branch = okena_git::get_current_branch(&worktree_path).unwrap_or_default();

        Ok(WorktreeRemovalPlan {
            project_id: project_id.to_string(),
            root_project_id,
            worktree_path,
            main_repo_path,
            target,
            branch,
            project_hooks,
            project_name,
            project_path,
            folder_id,
            folder_name,
        })
    }

    /// Resolve the project's recorded checkout root and verify it is an orphaned
    /// worktree of its parent repo. Never searches the filesystem for a root: a
    /// project whose recorded path is wrong must fail here rather than resolve
    /// onto some neighbouring repository we would then delete.
    fn orphaned_worktree(&self, project_id: &str) -> Result<okena_git::OrphanedWorktree, String> {
        let project = self
            .project(project_id)
            .ok_or_else(|| "Project not found".to_string())?;
        let metadata = project
            .worktree_info
            .as_ref()
            .ok_or_else(|| "Not a worktree project".to_string())?;
        let project_path = std::path::PathBuf::from(&project.path);
        let parent = self
            .project(&metadata.parent_project_id)
            .ok_or_else(|| "Worktree parent project not found".to_string())?;
        let checkout_root = if metadata.worktree_path.is_empty() {
            project_path.clone()
        } else {
            std::path::PathBuf::from(&metadata.worktree_path)
        };
        if !Self::physical_path_identity(&project_path)
            .starts_with(&Self::physical_path_identity(&checkout_root))
        {
            return Err("project path is outside its recorded worktree root".to_string());
        }
        okena_git::verify_orphaned_worktree(std::path::Path::new(&parent.path), &checkout_root)
            .map_err(|error| error.to_string())
    }

    /// Whether this project's checkout is present but no longer tracked by Git —
    /// the state in which the standard close can never succeed. Drives the
    /// force-remove affordance in the close dialog.
    pub fn worktree_is_orphaned(&self, project_id: &str) -> bool {
        self.orphaned_worktree(project_id).is_ok()
    }

    fn verified_worktree(&self, project_id: &str) -> Result<okena_git::VerifiedWorktree, String> {
        let project = self
            .project(project_id)
            .ok_or_else(|| "Project not found".to_string())?;
        let metadata = project
            .worktree_info
            .as_ref()
            .ok_or_else(|| "Not a worktree project".to_string())?;
        let project_path = std::path::PathBuf::from(&project.path);
        let parent = self
            .project(&metadata.parent_project_id)
            .ok_or_else(|| "Worktree parent project not found".to_string())?;
        let checkout_query = if metadata.worktree_path.is_empty() {
            project_path.clone()
        } else {
            std::path::PathBuf::from(&metadata.worktree_path)
        };
        let verified = okena_git::verify_linked_worktree_fresh(
            std::path::Path::new(&parent.path),
            &checkout_query,
        )
        .map_err(|error| error.to_string())?;
        // Refused here, before any hook, merge or teardown of a removal runs.
        verified
            .check_unlocked()
            .map_err(|error| error.to_string())?;
        if !metadata.worktree_path.is_empty()
            && Self::physical_path_identity(verified.checkout_path())
                != Self::physical_path_identity(std::path::Path::new(&metadata.worktree_path))
        {
            return Err("worktree path does not match its recorded checkout root".to_string());
        }
        if !Self::physical_path_identity(&project_path)
            .starts_with(&Self::physical_path_identity(verified.checkout_path()))
        {
            return Err(if metadata.worktree_path.is_empty() {
                "project path is outside its linked worktree root".to_string()
            } else {
                "worktree path does not match its recorded checkout root".to_string()
            });
        }
        Ok(verified)
    }

    /// Verify the project's checkout and that deleting it cannot remove another
    /// project's working directory. A close calls this before its hooks and
    /// merge, and removes only the checkout it got here.
    pub fn verify_worktree_removal_claim(
        &self,
        project_id: &str,
    ) -> Result<okena_git::VerifiedWorktree, String> {
        let checkout = self.verified_worktree(project_id)?;
        self.ensure_worktree_root_exclusively_owned(project_id, checkout.checkout_path())?;
        Ok(checkout)
    }

    /// Keep the authoritative project row while a daemon removal runs, but stop
    /// its terminals so their CWD cannot keep the checkout busy on Windows.
    pub fn prepare_background_worktree_removal(
        &mut self,
        project_id: &str,
        cx: &mut impl WorkspaceCx,
    ) -> Result<Vec<String>, String> {
        if self.lifecycle.is_creating(project_id) {
            return Err("worktree is still being created".to_string());
        }
        let project = self
            .project_mut(project_id)
            .ok_or_else(|| "Project not found".to_string())?;
        if project.worktree_info.is_none() {
            return Err("Not a worktree project".to_string());
        }

        let mut terminal_ids = project
            .layout
            .as_ref()
            .map_or_else(Vec::new, LayoutNode::collect_terminal_ids);
        terminal_ids.extend(project.hook_terminals.keys().cloned());
        terminal_ids.extend(project.service_terminals.values().cloned());
        if let Some(layout) = &mut project.layout {
            layout.clear_terminal_ids_except(&HashSet::new());
        }

        terminal_ids.extend(self.drain_pending_closes_for_project(project_id));
        terminal_ids.sort();
        terminal_ids.dedup();
        self.mark_closing_project_authoritative(project_id);
        self.notify_data(cx);
        Ok(terminal_ids)
    }

    /// Phase 2 of worktree removal (after its close hooks and `git worktree
    /// remove` have run): delete the project from workspace state and fire
    /// the `worktree_removed` hook from the `plan` snapshot. This is the single
    /// convergence point for every removal route, so the hook fires exactly once;
    /// the checkout is gone, so it runs from `main_repo_path` (OKENA_BRANCH still
    /// carries the removed branch). The hook fires headless (no PTY runner) since
    /// the project is already deleted — see [`fire_worktree_removed_hook`](Self::fire_worktree_removed_hook).
    pub fn finish_worktree_removal(
        &mut self,
        focus_manager: &mut FocusManager,
        plan: &WorktreeRemovalPlan,
        global_hooks: &HooksConfig,
        cx: &mut impl WorkspaceCx,
    ) {
        self.delete_project_without_project_close(focus_manager, &plan.project_id, cx);
        self.fire_worktree_removed_hook(plan, global_hooks, cx);
    }

    /// Fire the `on_worktree_removed` hook. Split out of
    /// [`finish_worktree_removal`](Self::finish_worktree_removal) so the
    /// optimistic deferred-close path can `delete_project` immediately (the
    /// client's row vanishes at once) and fire this only after the physical
    /// directory delete finishes — preserving the hook's "actually removed"
    /// semantics without making the row hang around for the whole `remove_dir_all`.
    ///
    /// Fires headless (no PTY runner). The project is already deleted, so a
    /// keep_alive PTY hook would have no project to register its terminal in:
    /// the shell would leak in the terminals registry unowned/undismissable and
    /// its monitor entry would stay Running forever (only registered hook
    /// terminals are ever finished, by `handle_hook_terminal_exits`). The
    /// headless path runs the command on a background thread and records the
    /// monitor entry's completion — and any failure — itself.
    pub fn fire_worktree_removed_hook(
        &self,
        plan: &WorktreeRemovalPlan,
        global_hooks: &HooksConfig,
        cx: &mut impl WorkspaceCx,
    ) {
        let monitor = cx.hook_monitor();
        let _ = hooks::fire_worktree_removed(
            &plan.project_hooks,
            global_hooks,
            &plan.project_id,
            &plan.root_project_id,
            &plan.project_name,
            &plan.main_repo_path,
            &plan.branch,
            &plan.main_repo_path,
            plan.folder_id.as_deref(),
            plan.folder_name.as_deref(),
            monitor.as_ref(),
            None,
        );
    }

    /// Close a worktree project: optionally stash/fetch/rebase/merge/push/
    /// delete-branch, then remove the worktree. Hook integration runs before
    /// the merge step and before the actual removal.
    ///
    /// Daemon-side port of the client `CloseWorktreeDialog::execute` pipeline:
    /// runs synchronously off the UI thread, so there is no `processing`/error
    /// UI state — failures return `Err` with the same message text. The
    /// stash-pop recovery on a failed merge step still runs; a failed recovery
    /// only logs a warning, and the original step error is returned.
    ///
    /// Inputs are recomputed authoritatively from git/state (the client request
    /// only carries the toggle booleans).
    #[allow(clippy::too_many_arguments)] // cohesive close-pipeline toggle flags
    pub fn close_worktree(
        &mut self,
        focus_manager: &mut FocusManager,
        project_id: &str,
        merge: bool,
        stash: bool,
        fetch: bool,
        push: bool,
        delete_branch: bool,
        global_hooks: &HooksConfig,
        protected: &process_sweep::ProtectedNames,
        cx: &mut impl WorkspaceCx,
    ) -> Result<(), String> {
        self.close_worktree_after_merge(
            focus_manager,
            project_id,
            merge,
            stash,
            fetch,
            push,
            delete_branch,
            None,
            global_hooks,
            protected,
            cx,
        )
    }

    /// [`close_worktree`](Self::close_worktree) for a close whose merge phase
    /// already ran elsewhere and left `merge_phase`. This pass runs with `merge`
    /// off and cannot recompute any of it: a stash it cannot see would drop the
    /// post-stash guard that protects changes made after it, and a hook may have
    /// changed which checkout and branch the project's path holds.
    #[allow(clippy::too_many_arguments)] // cohesive close-pipeline toggle flags
    pub fn close_worktree_after_merge(
        &mut self,
        focus_manager: &mut FocusManager,
        project_id: &str,
        merge: bool,
        stash: bool,
        fetch: bool,
        push: bool,
        delete_branch: bool,
        merge_phase: Option<FinishedMergePhase>,
        global_hooks: &HooksConfig,
        protected: &process_sweep::ProtectedNames,
        cx: &mut impl WorkspaceCx,
    ) -> Result<(), String> {
        // Reject up front while the worktree is still being created — before a
        // before_remove hook is spawned and a pending close (with its mirrored
        // `is_closing` marker) is registered. `begin_worktree_removal` has the
        // same guard as the backstop for every removal route, but by then the
        // hook has already run and the closing state would need unwinding.
        if self.lifecycle.is_creating(project_id) {
            return Err("worktree is still being created".to_string());
        }
        if self.lifecycle.is_closing(project_id) {
            return Err("worktree is already closing".to_string());
        }
        let mut checkout = self.verify_worktree_removal_claim(project_id)?;
        let mut merged_branch = None;
        let mut did_stash = false;
        if let Some(phase) = merge_phase {
            phase
                .checkout
                .revalidate()
                .map_err(|error| error.to_string())?;
            checkout = phase.checkout;
            merged_branch = phase.merged;
            did_stash = phase.did_stash;
        }
        // Recompute the git-derived values authoritatively (don't trust the client).
        let project = self
            .project(project_id)
            .ok_or_else(|| "Project not found".to_string())?;
        let project_name = project.name.clone();
        let project_path = project.path.clone();
        let project_hooks = project.hooks.clone();
        let root_project_id = project.root_project_id().to_owned();

        let main_repo_path = self.worktree_parent_path(project_id).unwrap_or_default();
        let branch =
            okena_git::get_current_branch(std::path::Path::new(&project_path)).unwrap_or_default();
        let default_branch = okena_git::get_default_branch(std::path::Path::new(&main_repo_path))
            .unwrap_or_default();
        // Refuse before any hook runs: below, `force_remove` is derived from
        // this, and an unknown status must never become `git worktree remove
        // --force` — that would strip git's own refusal exactly when we cannot
        // see what it is protecting.
        let is_dirty = close_dirty_state(&project_path)?;

        let merge_enabled =
            merge && (!is_dirty || stash) && !branch.is_empty() && !default_branch.is_empty();
        let stash_enabled = stash && is_dirty;
        let fetch_enabled = fetch;
        let push_enabled = push;

        let folder = self.folder_for_project_or_parent(project_id);
        let folder_id = folder.map(|f| f.id.clone());
        let folder_name = folder.map(|f| f.name.clone());

        let monitor = cx.hook_monitor();
        let runner = cx.hook_runner();

        // Step 1: If merge enabled, run the merge pipeline (pure git + headless
        // hooks — see `close_worktree_merge_git`; the daemon runs it off-reactor).
        if merge_enabled {
            match close_worktree_merge_git(
                stash_enabled,
                fetch_enabled,
                push_enabled,
                project_id,
                &root_project_id,
                &project_name,
                &project_path,
                &branch,
                &default_branch,
                &main_repo_path,
                &project_hooks,
                global_hooks,
                folder_id.as_deref(),
                folder_name.as_deref(),
                monitor.as_ref(),
            ) {
                CloseWorktreeGitOutcome::Ok {
                    did_stash: stashed,
                    merged,
                } => {
                    // A stash taken by an earlier phase of this close counts too.
                    did_stash |= stashed;
                    merged_branch = merged;
                }
                CloseWorktreeGitOutcome::RebaseConflict { error, hook_plan } => {
                    let (terminal_actions, hook_results) = hook_plan.map_or_else(
                        || (Vec::new(), Vec::new()),
                        |plan| {
                            hooks::execute_hook_action_plan(plan, monitor.as_ref(), runner.as_ref())
                        },
                    );
                    for (cmd, env) in terminal_actions {
                        self.add_terminal_with_command(project_id, &cmd, &env, cx);
                    }
                    self.register_hook_results(hook_results, cx);
                    return Err(error);
                }
                CloseWorktreeGitOutcome::Err(e) => return Err(e),
            }
        }
        // A branch may only be deleted once its work is merged and the checkout
        // holding it is gone: either this call merged it, or an earlier phase did.
        let branch_to_delete = merged_branch.filter(|_| delete_branch);

        let force_remove = is_dirty && !did_stash;

        // Step 2: before_worktree_remove hook
        // If the hook exists and we have a runner, fire it as a visible PTY terminal
        // and register a pending close — the actual removal happens when the hook exits.
        // If no hook or no runner, proceed with immediate removal.
        let has_before_remove_hook = project_hooks.worktree.before_remove.is_some()
            || global_hooks.worktree.before_remove.is_some();

        if has_before_remove_hook && runner.is_some() {
            // Fire hook as visible PTY terminal and defer removal
            let hook_results = hooks::fire_before_worktree_remove_async(
                &project_hooks,
                global_hooks,
                project_id,
                &root_project_id,
                &project_name,
                &project_path,
                &branch,
                &main_repo_path,
                folder_id.as_deref(),
                folder_name.as_deref(),
                monitor.as_ref(),
                runner.as_ref(),
            );

            let pending_terminal_id = hook_results.first().map(|r| r.terminal_id.clone());

            if let Some(hook_terminal_id) = pending_terminal_id {
                self.register_hook_results(hook_results, cx);

                // Register pending close — PTY exit handler will complete it
                self.register_pending_worktree_close(
                    PendingWorktreeClose {
                        project_id: project_id.to_string(),
                        hook_terminal_id,
                        did_stash,
                        branch_to_delete,
                    },
                    Some(checkout),
                );
                Ok(())
            } else {
                // Hook terminal failed to spawn — abort, don't remove
                Err("before_worktree_remove hook failed to start".to_string())
            }
        } else {
            // No hook or no runner — run headlessly then remove immediately
            if has_before_remove_hook
                && let Err(e) = hooks::fire_before_worktree_remove(
                    &project_hooks,
                    global_hooks,
                    project_id,
                    &root_project_id,
                    &project_name,
                    &project_path,
                    &branch,
                    &main_repo_path,
                    folder_id.as_deref(),
                    folder_name.as_deref(),
                    monitor.as_ref(),
                    None,
                )
            {
                return Err(format!(
                    "{}: {e}",
                    okena_core::api::BEFORE_REMOVE_HOOK_FAILED
                ));
            }
            checkout.revalidate().map_err(|error| error.to_string())?;

            // Fire on_dirty_worktree_close hook when closing dirty worktree without stash
            if force_remove {
                let (terminal_actions, hook_results) = hooks::fire_on_dirty_worktree_close(
                    &project_hooks,
                    global_hooks,
                    project_id,
                    &root_project_id,
                    &project_name,
                    &project_path,
                    &branch,
                    folder_id.as_deref(),
                    folder_name.as_deref(),
                    monitor.as_ref(),
                    runner.as_ref(),
                );
                for (cmd, env) in terminal_actions {
                    self.add_terminal_with_command(project_id, &cmd, &env, cx);
                }
                self.register_hook_results(hook_results, cx);
            }

            // Completes close hooks, removes the git worktree, and deletes the
            // project.
            let removed = self
                .begin_worktree_removal_of(project_id, checkout)
                .and_then(|plan| {
                    self.run_worktree_removal(
                        focus_manager,
                        &plan,
                        force_remove,
                        global_hooks,
                        protected,
                        cx,
                    )
                });
            if removed.is_ok()
                && let Some(branch) = branch_to_delete
                && let Err(error) = delete_closed_worktree_branch(&main_repo_path, &branch)
            {
                report_surviving_branch(&branch.name, &error, cx);
            }
            removed
        }
    }
}

/// Worktrees the user untracked while their checkout stayed on disk.
///
/// Discovery adds every linked worktree it finds, so removing one from the
/// sidebar has to be remembered or the next scan would put it straight back.
impl Workspace {
    /// Record that the worktree checked out at `checkout_path` was untracked.
    pub fn dismiss_worktree(&mut self, checkout_path: &str) {
        if !self.is_worktree_dismissed(std::path::Path::new(checkout_path)) {
            self.data
                .dismissed_worktree_paths
                .push(checkout_path.to_string());
        }
    }

    /// Forget a dismissal, because the user asked to track the worktree again.
    pub fn undismiss_worktree(&mut self, checkout_path: &std::path::Path) {
        let identity = Self::physical_path_identity(checkout_path);
        self.data.dismissed_worktree_paths.retain(|dismissed| {
            Self::physical_path_identity(std::path::Path::new(dismissed)) != identity
        });
    }

    pub fn is_worktree_dismissed(&self, checkout_path: &std::path::Path) -> bool {
        let identity = Self::physical_path_identity(checkout_path);
        self.data.dismissed_worktree_paths.iter().any(|dismissed| {
            Self::physical_path_identity(std::path::Path::new(dismissed)) == identity
        })
    }

    /// Drop the given dismissals. Discovery passes the ones whose checkout is
    /// gone, so a later worktree at the same path is tracked like a new one.
    /// Returns whether any was dropped.
    ///
    /// Matches entries verbatim, not by path identity: `paths` are entries read
    /// from this list, and resolving identities here would read the disk under
    /// the workspace lock.
    pub fn forget_dismissed_worktrees(&mut self, paths: &[String]) -> bool {
        let before = self.data.dismissed_worktree_paths.len();
        self.data
            .dismissed_worktree_paths
            .retain(|dismissed| !paths.contains(dismissed));
        self.data.dismissed_worktree_paths.len() != before
    }
}

/// A project that may take worktree rows: local, top-level, and not being
/// created or closed. Copied out under the workspace lock, so that the
/// repository reads of [`worktree_placement`] can run without it.
#[derive(Clone, Debug, PartialEq)]
pub struct WorktreeParentCandidate {
    pub id: String,
    pub path: String,
}

/// Where a path added as a project belongs, when it is a linked worktree.
#[derive(Clone, Debug, PartialEq)]
pub enum WorktreePlacement {
    /// Not a linked worktree: an ordinary top-level project.
    NotLinked,
    /// A linked worktree of the repository whose main checkout holds the
    /// project `parent_id`.
    Nest {
        parent_id: String,
        found: DiscoveredWorktree,
    },
    /// A linked worktree no project can take as a child; `reason` says why.
    TopLevel { reason: String },
}

/// Find the candidate `path` nests under when it lies in a linked worktree.
///
/// The parent is a candidate in the main checkout of the same repository
/// (same common Git directory), as for worktree discovery. Unlike discovery,
/// the path added stays the row's path, so among several candidates
/// (monorepo packages) the one at the same subdirectory wins, then the
/// deepest one enclosing it, then the first. Reads the repositories of
/// `path` and of every candidate.
pub fn worktree_placement(
    path: &std::path::Path,
    candidates: &[WorktreeParentCandidate],
) -> WorktreePlacement {
    let Some(linked) = okena_git::linked_worktree_checkout(path) else {
        return WorktreePlacement::NotLinked;
    };
    let root = canonical_path(&linked.root);
    let Some(branch) = linked.branch else {
        return WorktreePlacement::TopLevel {
            reason: format!(
                "the worktree at {} has a detached HEAD; check out a branch, then nest it with `okena project set-parent`",
                root.display()
            ),
        };
    };
    let Some(main_checkout) = linked.main_checkout else {
        return WorktreePlacement::TopLevel {
            reason: format!(
                "its repository {} is bare, so no project is its main checkout",
                linked.common_dir.display()
            ),
        };
    };
    let subdir = canonical_path(path)
        .strip_prefix(&root)
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default();
    let root = root.to_string_lossy().into_owned();

    let mut enclosing: Option<(usize, WorktreePlacement)> = None;
    let mut first = None;
    for candidate in candidates {
        let candidate_path = std::path::Path::new(&candidate.path);
        if !is_main_checkout_of(candidate_path, &linked.common_dir) {
            continue;
        }
        let (git_root, parent_subdir) = okena_git::resolve_git_root_and_subdir(candidate_path);
        let placement = WorktreePlacement::Nest {
            parent_id: candidate.id.clone(),
            found: DiscoveredWorktree::new(&root, &branch, &git_root, &subdir),
        };
        if parent_subdir == subdir {
            return placement;
        }
        if subdir.starts_with(&parent_subdir) {
            let depth = parent_subdir.components().count();
            if enclosing.as_ref().is_none_or(|(best, _)| depth > *best) {
                enclosing = Some((depth, placement));
            }
        } else if first.is_none() {
            first = Some(placement);
        }
    }
    enclosing
        .map(|(_, placement)| placement)
        .or(first)
        .unwrap_or_else(|| WorktreePlacement::TopLevel {
            reason: format!(
                "no project is its repository's main checkout {}; add that, then nest this one with `okena project set-parent`",
                main_checkout.display()
            ),
        })
}

/// Worktree parentage of existing rows: where a new path goes, moving a row
/// between parents, and the branch a worktree add cannot take.
impl Workspace {
    /// The projects that may take worktree rows, in sidebar order.
    pub fn worktree_parent_candidates(&self) -> Vec<WorktreeParentCandidate> {
        self.projects_in_sidebar_order()
            .into_iter()
            .filter(|project| self.can_parent_worktrees(project))
            .map(|project| WorktreeParentCandidate {
                id: project.id.clone(),
                path: project.path.clone(),
            })
            .collect()
    }

    /// [`worktree_placement`] against the current candidates. Reads the
    /// repositories while the caller holds the workspace.
    pub fn worktree_placement(&self, path: &std::path::Path) -> WorktreePlacement {
        worktree_placement(path, &self.worktree_parent_candidates())
    }

    /// Make `project_id` a worktree of `parent_id`, or with `None` a
    /// top-level project again. Only the rows change: the project keeps its
    /// id, layout and running terminals, and nothing on disk is touched.
    pub fn set_project_parent(
        &mut self,
        project_id: &str,
        parent_id: Option<&str>,
        cx: &mut impl WorkspaceCx,
    ) -> Result<(), String> {
        let project = self
            .project(project_id)
            .ok_or_else(|| format!("project not found: {project_id}"))?;
        if self.is_creating_project(project_id) || self.is_project_closing(project_id) {
            return Err(format!(
                "'{}' is being created or closed; try again once it settles",
                project.name
            ));
        }
        let metadata = match parent_id {
            Some(parent_id) => match self.worktree_metadata_under(project, parent_id)? {
                Some(metadata) => Some(metadata),
                None => return Ok(()),
            },
            None if project.worktree_info.is_none() => return Ok(()),
            None => None,
        };
        let old_parent = project
            .worktree_info
            .as_ref()
            .map(|wt| wt.parent_project_id.clone());

        for row in &mut self.data.projects {
            row.worktree_ids.retain(|id| id != project_id);
        }
        if let Some(row) = self.data.projects.iter_mut().find(|p| p.id == project_id) {
            row.worktree_info = metadata;
        }
        match parent_id {
            Some(parent_id) => self.add_to_worktree_ids(parent_id, project_id),
            None => self.place_after(project_id, old_parent.as_deref()),
        }
        self.notify_data(cx);
        Ok(())
    }

    /// The metadata `project` gets as a worktree of `parent_id`, `None` when
    /// it is one already, or why it cannot be one.
    fn worktree_metadata_under(
        &self,
        project: &ProjectData,
        parent_id: &str,
    ) -> Result<Option<crate::state::WorktreeMetadata>, String> {
        let parent = self
            .project(parent_id)
            .ok_or_else(|| format!("project not found: {parent_id}"))?;
        if parent.id == project.id {
            return Err(format!("'{}' cannot be its own parent", project.name));
        }
        if let Some(wt) = &parent.worktree_info {
            let root = self
                .project(&wt.parent_project_id)
                .map_or(wt.parent_project_id.as_str(), |p| p.name.as_str());
            return Err(format!(
                "'{}' is itself a worktree of '{root}'; use that project as the parent",
                parent.name
            ));
        }
        if !self.can_parent_worktrees(parent) {
            return Err(format!(
                "'{}' cannot take worktrees: it is remote, or being created or closed",
                parent.name
            ));
        }
        if !project.worktree_ids.is_empty() {
            return Err(format!(
                "'{}' has {} worktree(s) of its own; move or remove them first",
                project.name,
                project.worktree_ids.len()
            ));
        }
        if project.connection_id.is_some() {
            return Err(format!("'{}' is a remote project", project.name));
        }
        if project
            .worktree_info
            .as_ref()
            .is_some_and(|wt| wt.parent_project_id == parent_id)
        {
            return Ok(None);
        }

        let project_path = std::path::Path::new(&project.path);
        let linked = okena_git::linked_worktree_checkout(project_path).ok_or_else(|| {
            format!(
                "'{}' ({}) is not in a linked git worktree",
                project.name, project.path
            )
        })?;
        let branch = linked.branch.ok_or_else(|| {
            format!(
                "'{}' has a detached HEAD; check out a branch first",
                project.name
            )
        })?;
        let Some(main_checkout) = &linked.main_checkout else {
            return Err(format!(
                "the repository of '{}' ({}) is bare: it has no main checkout to nest under",
                project.name,
                linked.common_dir.display()
            ));
        };
        let parent_path = std::path::Path::new(&parent.path);
        if !is_main_checkout_of(parent_path, &linked.common_dir) {
            return Err(format!(
                "'{}' is not in {}, the main checkout of the repository of '{}'",
                parent.name,
                main_checkout.display(),
                project.name
            ));
        }
        let (git_root, _) = okena_git::resolve_git_root_and_subdir(parent_path);
        let (color_override, custom_name) = project
            .worktree_info
            .as_ref()
            .map_or((None, false), |wt| (wt.color_override, wt.custom_name));
        Ok(Some(crate::state::WorktreeMetadata {
            parent_project_id: parent_id.to_string(),
            color_override,
            custom_name,
            main_repo_path: git_root.to_string_lossy().into_owned(),
            worktree_path: canonical_path(&linked.root).to_string_lossy().into_owned(),
            branch_name: branch,
        }))
    }

    /// Whether `project` may be the parent of worktree rows.
    fn can_parent_worktrees(&self, project: &ProjectData) -> bool {
        project.worktree_info.is_none()
            && project.connection_id.is_none()
            && !self.is_creating_project(&project.id)
            && !self.is_project_closing(&project.id)
    }

    /// Put a top-level `project_id` right after `anchor` (in its folder when
    /// it has one), or last when there is no anchor.
    fn place_after(&mut self, project_id: &str, anchor: Option<&str>) {
        // A row orphaned by its parent's deletion is in `project_order` already.
        self.data.project_order.retain(|id| id != project_id);
        for folder in &mut self.data.folders {
            folder.project_ids.retain(|id| id != project_id);
        }
        let id = project_id.to_string();
        if let Some(anchor) = anchor {
            for folder in &mut self.data.folders {
                if let Some(index) = folder.project_ids.iter().position(|p| p == anchor) {
                    folder.project_ids.insert(index + 1, id);
                    return;
                }
            }
            if let Some(index) = self.data.project_order.iter().position(|p| p == anchor) {
                self.data.project_order.insert(index + 1, id);
                return;
            }
        }
        self.data.project_order.push(id);
    }

    /// Projects as the sidebar lists them: `project_order` with each folder
    /// expanded in place, then any project in neither.
    fn projects_in_sidebar_order(&self) -> Vec<&ProjectData> {
        let mut ids: Vec<&str> = Vec::new();
        for entry in &self.data.project_order {
            match self.data.folders.iter().find(|folder| &folder.id == entry) {
                Some(folder) => ids.extend(folder.project_ids.iter().map(String::as_str)),
                None => ids.push(entry),
            }
        }
        let mut seen = HashSet::new();
        let mut ordered: Vec<&ProjectData> = ids
            .into_iter()
            .filter(|id| seen.insert(*id))
            .filter_map(|id| self.project(id))
            .collect();
        ordered.extend(
            self.data
                .projects
                .iter()
                .filter(|project| !seen.contains(project.id.as_str())),
        );
        ordered
    }

    /// What to tell a worktree add that git would refuse because `in_use`
    /// has its branch checked out, with how to use that checkout instead.
    /// Resolves project paths on disk; it runs only on that refusal.
    pub fn branch_in_use_message(
        &self,
        parent_id: &str,
        in_use: &okena_git::BranchInUse,
    ) -> String {
        let head = format!(
            "Branch '{}' is already checked out at {}",
            in_use.branch,
            in_use.checkout.display()
        );
        if in_use.main_checkout {
            return format!(
                "{head}, the repository's main checkout; git checks a branch out in one worktree at a time"
            );
        }
        if !in_use.checkout.exists() {
            return format!(
                "{head}, a worktree whose directory is gone; run `git worktree prune` in the repository, then try again"
            );
        }
        let checkout = canonical_path(&in_use.checkout);
        let owner = self.data.projects.iter().find(|project| {
            canonical_path(std::path::Path::new(&project.path)).starts_with(&checkout)
                || project.worktree_info.as_ref().is_some_and(|wt| {
                    canonical_path(std::path::Path::new(&wt.worktree_path)) == checkout
                })
        });
        let parent_id = self
            .project(parent_id)
            .map_or(parent_id, |parent| parent.root_project_id());
        match owner {
            None => format!(
                "{head}, a worktree Okena does not track. Add it instead: okena project add {}",
                okena_core::shell::shell_quote(&in_use.checkout.to_string_lossy())
            ),
            Some(owner) if owner.worktree_info.is_none() => format!(
                "{head}, the project '{}'. Nest it under its parent instead: okena project set-parent {} {parent_id}",
                owner.name, owner.id
            ),
            Some(owner) => format!("{head}, the worktree '{}'", owner.name),
        }
    }
}

/// `path` with symlinks resolved, or unchanged when it cannot be resolved.
fn canonical_path(path: &std::path::Path) -> std::path::PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Whether `path` lies in the main checkout of the repository whose common
/// Git directory is `common_dir`.
fn is_main_checkout_of(path: &std::path::Path, common_dir: &std::path::Path) -> bool {
    okena_git::linked_worktree_checkout(path).is_none()
        && okena_git::get_repo_common_dir(path).as_deref() == Some(common_dir)
}

#[cfg(test)]
mod merge_pipeline_tests {
    use super::{
        CloseWorktreeGitOutcome, WorktreeRemovalPlan, WorktreeRemovalTarget, close_dirty_state,
        close_worktree_merge_git,
    };
    use super::{MergedBranch, delete_closed_worktree_branch, surviving_branch_toast};
    use crate::hook_monitor::{HookMonitor, HookStatus};
    use crate::settings::{HooksConfig, ProjectHooks, WorktreeHooks};
    use std::path::Path;
    use std::process::Command;

    struct TestRepo {
        root: std::path::PathBuf,
    }

    impl TestRepo {
        fn new() -> Self {
            let root = std::env::temp_dir()
                .join(format!("okena-post-merge-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&root).unwrap();
            Self { root }
        }
    }

    impl Drop for TestRepo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn git(args: &[&str]) {
        // The user's global config may sign commits; parallel tests then all
        // queue on one gpg-agent, which fails some of them ("signing failed:
        // Cannot allocate memory"). Fixture commits prove nothing by signing.
        let output = Command::new("git")
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn path_str(path: &Path) -> &str {
        path.to_str().expect("test path is utf-8")
    }

    fn rev_parse(repo: &Path, rev: &str) -> String {
        let output = Command::new("git")
            .args(["-C", path_str(repo), "rev-parse", rev])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git rev-parse {} failed: {}",
            rev,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// A main repo with one commit on `main` and a `feature` worktree ahead of it.
    fn main_repo_with_feature_worktree(
        fixture: &TestRepo,
    ) -> (std::path::PathBuf, std::path::PathBuf) {
        let main_repo = fixture.root.join("main");
        let worktree = fixture.root.join("worktree");
        git(&["init", "-b", "main", path_str(&main_repo)]);
        git(&[
            "-C",
            path_str(&main_repo),
            "config",
            "user.email",
            "okena@example.invalid",
        ]);
        git(&[
            "-C",
            path_str(&main_repo),
            "config",
            "user.name",
            "Okena Test",
        ]);
        // Persisted, not only passed by `git()`: the merge pipeline under test
        // writes its own `--no-ff` merge commit here and would sign that too.
        git(&[
            "-C",
            path_str(&main_repo),
            "config",
            "commit.gpgsign",
            "false",
        ]);
        std::fs::write(main_repo.join("base.txt"), "base\n").unwrap();
        git(&["-C", path_str(&main_repo), "add", "base.txt"]);
        git(&["-C", path_str(&main_repo), "commit", "-m", "base"]);
        git(&[
            "-C",
            path_str(&main_repo),
            "worktree",
            "add",
            "-b",
            "feature",
            path_str(&worktree),
        ]);
        std::fs::write(worktree.join("feature.txt"), "feature\n").unwrap();
        git(&["-C", path_str(&worktree), "add", "feature.txt"]);
        git(&["-C", path_str(&worktree), "commit", "-m", "feature"]);
        (main_repo, worktree)
    }

    #[test]
    fn merge_refuses_a_parent_checkout_on_another_branch() {
        let fixture = TestRepo::new();
        let (main_repo, worktree) = main_repo_with_feature_worktree(&fixture);
        git(&["-C", path_str(&main_repo), "checkout", "-b", "develop"]);
        let main_before = rev_parse(&main_repo, "main");
        let develop_before = rev_parse(&main_repo, "develop");

        let outcome = close_worktree_merge_git(
            false,
            false,
            false,
            "p1",
            "main",
            "Project",
            path_str(&worktree),
            "feature",
            "main",
            path_str(&main_repo),
            &HooksConfig::default(),
            &HooksConfig::default(),
            None,
            None,
            None,
        );

        match outcome {
            CloseWorktreeGitOutcome::Err(error) => assert!(
                error.contains("is on 'develop'") && error.contains("'main'"),
                "unexpected error: {error}"
            ),
            other => panic!(
                "expected a refusal, got {}",
                match other {
                    CloseWorktreeGitOutcome::Ok { .. } => "Ok",
                    CloseWorktreeGitOutcome::RebaseConflict { .. } => "RebaseConflict",
                    CloseWorktreeGitOutcome::Err(_) => unreachable!(),
                }
            ),
        }
        assert_eq!(rev_parse(&main_repo, "develop"), develop_before);
        assert_eq!(rev_parse(&main_repo, "main"), main_before);
    }

    #[test]
    fn post_merge_is_finished_before_merge_pipeline_returns() {
        let fixture = TestRepo::new();
        let (main_repo, worktree) = main_repo_with_feature_worktree(&fixture);

        let hooks = HooksConfig {
            worktree: WorktreeHooks {
                post_merge: Some("git --version".to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        let monitor = HookMonitor::new();
        let outcome = close_worktree_merge_git(
            false,
            false,
            false,
            "p1",
            "main",
            "Project",
            path_str(&worktree),
            "feature",
            "main",
            path_str(&main_repo),
            &hooks,
            &HooksConfig::default(),
            None,
            None,
            Some(&monitor),
        );

        assert!(matches!(
            outcome,
            CloseWorktreeGitOutcome::Ok {
                did_stash: false,
                ..
            }
        ));
        let history = monitor.history();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].hook_type, "post_merge");
        assert!(matches!(history[0].status, HookStatus::Succeeded { .. }));
        assert!(history[0].terminal_id.is_none());
    }

    /// The second destination check exists for this: the first one passed, and
    /// the hook moved HEAD after it.
    #[cfg(unix)]
    #[test]
    fn a_pre_merge_hook_that_moves_head_is_caught_before_the_merge() {
        let fixture = TestRepo::new();
        let (main_repo, worktree) = main_repo_with_feature_worktree(&fixture);
        let main_before = rev_parse(&main_repo, "main");

        // Dirty the checkout so the pipeline stashes: the refusal has to hand
        // the work back, not strand it in the stash list.
        std::fs::write(worktree.join("wip.txt"), "wip\n").unwrap();
        git(&["-C", path_str(&worktree), "add", "wip.txt"]);

        let hooks = HooksConfig {
            worktree: WorktreeHooks {
                pre_merge: Some(
                    "git -C \"$OKENA_MAIN_REPO_PATH\" checkout -q -b develop".to_string(),
                ),
                ..Default::default()
            },
            ..Default::default()
        };

        let outcome = close_worktree_merge_git(
            true,
            false,
            false,
            "p1",
            "main",
            "Project",
            path_str(&worktree),
            "feature",
            "main",
            path_str(&main_repo),
            &hooks,
            &HooksConfig::default(),
            None,
            None,
            None,
        );

        let CloseWorktreeGitOutcome::Err(error) = outcome else {
            panic!("a hook that moved HEAD must not reach the merge");
        };
        assert!(
            error.contains("'develop'") && error.contains("'main'"),
            "the refusal must name both branches: {error}"
        );
        assert_eq!(
            rev_parse(&main_repo, "main"),
            main_before,
            "nothing may be merged into the branch the hook left behind"
        );
        assert_eq!(
            rev_parse(&main_repo, "develop"),
            main_before,
            "nor into the branch the hook switched to"
        );
        assert!(
            worktree.join("wip.txt").exists(),
            "the stash must be popped back on the refusal"
        );
    }

    fn local_branches(repo: &Path) -> String {
        let output = Command::new("git")
            .args(["-C", path_str(repo), "branch", "--format=%(refname:short)"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// `feature` as a close that had nothing to rebase leaves it.
    fn merged_feature(repo: &Path) -> MergedBranch {
        MergedBranch {
            name: "feature".to_string(),
            tip_before_rebase: rev_parse(repo, "refs/heads/feature"),
        }
    }

    /// Without an `origin` there is no remote branch to delete. Reporting that
    /// would put a warning on every close in a repository that has no remote.
    #[test]
    fn a_repository_without_a_remote_reports_a_clean_branch_cleanup() {
        let tmp = TestRepo::new();
        let repo = tmp.root.join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&["-C", path_str(&repo), "init", "-q"]);
        git(&["-C", path_str(&repo), "config", "user.name", "Test"]);
        git(&[
            "-C",
            path_str(&repo),
            "config",
            "user.email",
            "test@example.com",
        ]);
        git(&[
            "-C",
            path_str(&repo),
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "root",
        ]);
        git(&["-C", path_str(&repo), "branch", "feature"]);

        assert_eq!(
            delete_closed_worktree_branch(path_str(&repo), &merged_feature(&repo)),
            Ok(())
        );
        assert!(!local_branches(&repo).contains("feature"));
    }

    /// A branch the close was asked to delete but could not is the one thing
    /// worth surfacing: the checkout is gone and cannot be got back, the branch
    /// is still there and the user has to decide what to do with it.
    #[test]
    fn an_unmerged_branch_survives_the_close_and_says_so() {
        let tmp = TestRepo::new();
        let repo = tmp.root.join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&["-C", path_str(&repo), "init", "-q"]);
        git(&["-C", path_str(&repo), "config", "user.name", "Test"]);
        git(&[
            "-C",
            path_str(&repo),
            "config",
            "user.email",
            "test@example.com",
        ]);
        git(&[
            "-C",
            path_str(&repo),
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "root",
        ]);
        git(&["-C", path_str(&repo), "branch", "feature"]);
        git(&[
            "-C",
            path_str(&repo),
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "unmerged",
        ]);
        git(&["-C", path_str(&repo), "branch", "-f", "feature", "HEAD"]);
        git(&["-C", path_str(&repo), "reset", "-q", "--hard", "HEAD~1"]);

        let outcome = delete_closed_worktree_branch(path_str(&repo), &merged_feature(&repo));

        let error = outcome.expect_err("an unmerged branch is not deleted by `branch -d`");
        assert!(error.starts_with("local:"), "{error}");
        assert!(local_branches(&repo).contains("feature"));

        let toast = surviving_branch_toast("feature", &error);
        assert_eq!(toast.level, okena_state::ToastLevel::Warning);
        assert!(toast.message.contains("feature"));
        assert_eq!(toast.detail.as_deref(), Some(error.as_str()));
    }

    /// The whole reason the deletion left the merge pipeline: Git refuses to
    /// delete a branch a checkout still holds, and that refusal was only logged.
    #[test]
    fn a_branch_is_deleted_only_once_its_checkout_is_gone() {
        let fixture = TestRepo::new();
        let (main_repo, worktree) = main_repo_with_feature_worktree(&fixture);
        let remote = fixture.root.join("remote.git");
        git(&["init", "--bare", "-b", "main", path_str(&remote)]);
        git(&[
            "-C",
            path_str(&main_repo),
            "remote",
            "add",
            "origin",
            path_str(&remote),
        ]);
        git(&["-C", path_str(&main_repo), "push", "-q", "origin", "main"]);
        git(&["-C", path_str(&worktree), "push", "-q", "origin", "feature"]);
        // `git branch -d` also refuses an unmerged branch; the close deletes
        // one it has just merged.
        git(&[
            "-C",
            path_str(&main_repo),
            "merge",
            "--no-ff",
            "-q",
            "-m",
            "merge",
            "feature",
        ]);

        let feature = merged_feature(&main_repo);
        let held = delete_closed_worktree_branch(path_str(&main_repo), &feature);
        assert!(
            local_branches(&main_repo).contains("feature"),
            "git cannot delete a branch its worktree still holds"
        );
        assert!(
            held.is_err_and(|e| e.starts_with("local:")),
            "and the caller has to learn the branch survived"
        );

        git(&[
            "-C",
            path_str(&main_repo),
            "worktree",
            "remove",
            "--force",
            path_str(&worktree),
        ]);
        let cleaned = delete_closed_worktree_branch(path_str(&main_repo), &feature);

        assert_eq!(cleaned, Ok(()));
        assert!(
            !local_branches(&main_repo).contains("feature"),
            "the local branch must be gone once its checkout is"
        );
        assert!(
            !local_branches(&remote).contains("feature"),
            "and so must the remote one"
        );
    }

    /// `feature` pushed with its upstream set and `main` moved on, so the close
    /// has to rebase it. Returns the main repo, the worktree and the bare origin.
    fn pushed_feature_behind_main(
        fixture: &TestRepo,
    ) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        let (main_repo, worktree) = main_repo_with_feature_worktree(fixture);
        let origin = fixture.root.join("origin.git");
        let (main, origin_url) = (path_str(&main_repo), path_str(&origin));
        git(&["init", "-q", "--bare", "-b", "main", origin_url]);
        git(&["-C", main, "remote", "add", "origin", origin_url]);
        git(&["-C", main, "push", "-q", "-u", "origin", "main", "feature"]);
        std::fs::write(main_repo.join("later.txt"), "later\n").unwrap();
        git(&["-C", main, "add", "later.txt"]);
        git(&["-C", main, "commit", "-q", "-m", "later"]);
        (main_repo, worktree, origin)
    }

    /// Commits to `feature` in another clone and pushes it to origin.
    fn colleague_pushes_to_feature(fixture: &TestRepo, origin: &Path) -> String {
        let clone = fixture.root.join("colleague");
        let path = path_str(&clone);
        git(&["clone", "-q", "-b", "feature", path_str(origin), path]);
        git(&[
            "-C",
            path,
            "-c",
            "user.name=Colleague",
            "-c",
            "user.email=colleague@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "colleague",
        ]);
        git(&["-C", path, "push", "-q", "origin", "feature"]);
        rev_parse(&clone, "HEAD")
    }

    /// Merges `feature`, removes its checkout, runs `before_delete` and then
    /// deletes the branch, in the order a close does.
    fn close_and_delete_feature(
        main_repo: &Path,
        worktree: &Path,
        fetch: bool,
        before_delete: impl FnOnce(),
    ) -> Result<(), String> {
        let outcome = close_worktree_merge_git(
            false,
            fetch,
            false,
            "p1",
            "main",
            "Project",
            path_str(worktree),
            "feature",
            "main",
            path_str(main_repo),
            &HooksConfig::default(),
            &HooksConfig::default(),
            None,
            None,
            None,
        );
        let CloseWorktreeGitOutcome::Ok {
            merged: Some(merged),
            ..
        } = outcome
        else {
            panic!("the close must merge");
        };
        assert_ne!(
            rev_parse(main_repo, "feature"),
            merged.tip_before_rebase,
            "the fixture must make the close rebase"
        );
        git(&[
            "-C",
            path_str(main_repo),
            "worktree",
            "remove",
            path_str(worktree),
        ]);
        before_delete();
        delete_closed_worktree_branch(path_str(main_repo), &merged)
    }

    #[test]
    fn a_pushed_branch_the_close_rebased_is_deleted_on_both_sides() {
        let fixture = TestRepo::new();
        let (main_repo, worktree, origin) = pushed_feature_behind_main(&fixture);

        let deleted = close_and_delete_feature(&main_repo, &worktree, true, || {});

        assert_eq!(deleted, Ok(()));
        assert!(!local_branches(&main_repo).contains("feature"));
        assert!(!local_branches(&origin).contains("feature"));
    }

    /// Nothing but the remote branch refers to a colleague's commit, whether
    /// this repository fetched it before the close, or never.
    #[test]
    fn a_remote_branch_with_unmerged_commits_survives_the_close_and_says_so() {
        for fetch in [true, false] {
            let fixture = TestRepo::new();
            let (main_repo, worktree, origin) = pushed_feature_behind_main(&fixture);
            let theirs = colleague_pushes_to_feature(&fixture, &origin);

            let error = close_and_delete_feature(&main_repo, &worktree, fetch, || {})
                .expect_err("the remote branch must stay");

            assert_eq!(rev_parse(&origin, "feature"), theirs, "fetch: {fetch}");
            assert!(
                error.contains("remote: kept, origin/feature has commits that were not merged"),
                "{error}"
            );
        }
    }

    /// The window between the check and the deletion.
    #[test]
    fn a_remote_branch_that_moved_after_the_check_is_not_deleted() {
        let fixture = TestRepo::new();
        let (main_repo, _worktree, origin) = pushed_feature_behind_main(&fixture);
        let checked = okena_git::remote_branch_tip(&main_repo, "feature")
            .unwrap()
            .expect("feature is on origin");
        let theirs = colleague_pushes_to_feature(&fixture, &origin);

        let error = okena_git::delete_remote_branch(&main_repo, "feature", &checked)
            .expect_err("the lease must hold")
            .to_string();
        assert!(error.contains("stale info"), "{error}");
        assert_eq!(rev_parse(&origin, "feature"), theirs);
    }

    /// The close rebases, and a rebase drops merge commits.
    #[test]
    fn a_change_made_in_a_merge_commit_keeps_the_remote_branch() {
        let fixture = TestRepo::new();
        let (main_repo, worktree, origin) = pushed_feature_behind_main(&fixture);
        let path = path_str(&worktree);
        git(&["-C", path, "merge", "-q", "--no-commit", "main"]);
        std::fs::write(worktree.join("fix.txt"), "fix\n").unwrap();
        git(&["-C", path, "add", "fix.txt"]);
        git(&["-C", path, "commit", "-q", "-m", "merge main with a fix"]);
        git(&["-C", path, "push", "-q", "origin", "feature"]);
        let pushed = rev_parse(&worktree, "HEAD");

        let error = close_and_delete_feature(&main_repo, &worktree, true, || {})
            .expect_err("the remote branch must stay");

        assert!(!main_repo.join("fix.txt").exists(), "the rebase dropped it");
        assert_eq!(rev_parse(&origin, "feature"), pushed);
        assert!(
            error.contains("a merge commit that the rebase left out"),
            "{error}"
        );
    }

    /// The branch may exist only on the fork that `origin` pushes to.
    #[test]
    fn a_branch_behind_a_separate_push_url_is_deleted_there() {
        let fixture = TestRepo::new();
        let (main_repo, worktree, fork) = pushed_feature_behind_main(&fixture);
        let canonical = fixture.root.join("canonical.git");
        let main = path_str(&main_repo);
        git(&["init", "-q", "--bare", path_str(&canonical)]);
        git(&[
            "-C",
            main,
            "remote",
            "set-url",
            "--push",
            "origin",
            path_str(&fork),
        ]);
        git(&[
            "-C",
            main,
            "remote",
            "set-url",
            "origin",
            path_str(&canonical),
        ]);

        let _ = close_and_delete_feature(&main_repo, &worktree, false, || {});

        assert!(!local_branches(&fork).contains("feature"));
    }

    #[test]
    fn an_unreachable_origin_is_reported_after_the_close() {
        let fixture = TestRepo::new();
        let (main_repo, worktree, _origin) = pushed_feature_behind_main(&fixture);

        let error = close_and_delete_feature(&main_repo, &worktree, false, || {
            let gone = fixture.root.join("gone.git");
            git(&[
                "-C",
                path_str(&main_repo),
                "remote",
                "set-url",
                "origin",
                path_str(&gone),
            ]);
        })
        .expect_err("the remote branch must stay");

        assert!(
            error.contains("remote: kept, could not check origin/feature"),
            "{error}"
        );
    }

    /// The happy path with the remaining toggles on — the regression control for
    /// the destination checks above, and the only place `push` is exercised.
    #[test]
    fn a_close_that_fetches_and_pushes_carries_the_merge_to_the_remote() {
        let fixture = TestRepo::new();
        let (main_repo, worktree) = main_repo_with_feature_worktree(&fixture);
        let remote = fixture.root.join("remote.git");
        git(&["init", "--bare", "-b", "main", path_str(&remote)]);
        git(&[
            "-C",
            path_str(&main_repo),
            "remote",
            "add",
            "origin",
            path_str(&remote),
        ]);
        git(&["-C", path_str(&main_repo), "push", "-q", "origin", "main"]);
        let feature_tip = rev_parse(&worktree, "HEAD");

        let outcome = close_worktree_merge_git(
            false,
            true,
            true,
            "p1",
            "main",
            "Project",
            path_str(&worktree),
            "feature",
            "main",
            path_str(&main_repo),
            &HooksConfig::default(),
            &HooksConfig::default(),
            None,
            None,
            None,
        );

        assert!(matches!(
            outcome,
            CloseWorktreeGitOutcome::Ok {
                did_stash: false,
                ..
            }
        ));
        let merged = rev_parse(&main_repo, "main");
        assert_ne!(merged, feature_tip, "--no-ff must leave a merge commit");
        assert_eq!(
            rev_parse(&main_repo, "main^2"),
            feature_tip,
            "the feature tip must be the second parent of the merge"
        );
        assert_eq!(
            rev_parse(&remote, "main"),
            merged,
            "push must carry the merge to the remote"
        );
    }

    #[test]
    fn removal_plan_finishes_close_hooks_while_checkout_exists() {
        let fixture = TestRepo::new();
        let main_repo = fixture.root.join("main");
        let worktree = fixture.root.join("worktree");
        git(&["init", "-b", "main", path_str(&main_repo)]);
        git(&[
            "-C",
            path_str(&main_repo),
            "config",
            "user.email",
            "okena@example.invalid",
        ]);
        git(&[
            "-C",
            path_str(&main_repo),
            "config",
            "user.name",
            "Okena Test",
        ]);
        std::fs::write(main_repo.join("base.txt"), "base\n").unwrap();
        git(&["-C", path_str(&main_repo), "add", "base.txt"]);
        git(&["-C", path_str(&main_repo), "commit", "-m", "base"]);
        git(&[
            "-C",
            path_str(&main_repo),
            "worktree",
            "add",
            "-b",
            "feature",
            path_str(&worktree),
        ]);
        let verified_worktree =
            okena_git::verify_linked_worktree_fresh(&main_repo, &worktree).unwrap();
        let hooks = HooksConfig {
            project: ProjectHooks {
                on_close: Some("echo project > project-close.txt".to_string()),
                ..Default::default()
            },
            worktree: WorktreeHooks {
                on_close: Some("echo worktree > worktree-close.txt".to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        let plan = WorktreeRemovalPlan {
            project_id: "p1".to_string(),
            root_project_id: "main".to_string(),
            worktree_path: worktree.clone(),
            main_repo_path: main_repo.to_string_lossy().into_owned(),
            target: WorktreeRemovalTarget::Linked(verified_worktree),
            branch: "feature".to_string(),
            project_hooks: hooks,
            project_name: "Project".to_string(),
            project_path: worktree.to_string_lossy().into_owned(),
            folder_id: None,
            folder_name: None,
        };
        let monitor = HookMonitor::new();

        plan.fire_close_hooks_headless(&HooksConfig::default(), Some(&monitor));

        assert!(worktree.join("worktree-close.txt").exists());
        assert!(worktree.join("project-close.txt").exists());
        let history = monitor.history();
        assert_eq!(history.len(), 2);
        assert!(
            history
                .iter()
                .all(|entry| matches!(entry.status, HookStatus::Succeeded { .. }))
        );
    }

    /// A main repo with one linked worktree holding uncommitted work, plus the
    /// name of the worktree's admin directory.
    fn dirty_linked_worktree(fixture: &TestRepo) -> (std::path::PathBuf, std::path::PathBuf) {
        let main_repo = fixture.root.join("main");
        let worktree = fixture.root.join("worktree");
        git(&["init", "-b", "main", path_str(&main_repo)]);
        git(&[
            "-C",
            path_str(&main_repo),
            "config",
            "user.email",
            "okena@example.invalid",
        ]);
        git(&[
            "-C",
            path_str(&main_repo),
            "config",
            "user.name",
            "Okena Test",
        ]);
        std::fs::write(main_repo.join("base.txt"), "base\n").unwrap();
        git(&["-C", path_str(&main_repo), "add", "base.txt"]);
        git(&["-C", path_str(&main_repo), "commit", "-m", "base"]);
        git(&[
            "-C",
            path_str(&main_repo),
            "worktree",
            "add",
            "-b",
            "feature",
            path_str(&worktree),
        ]);
        std::fs::write(worktree.join("base.txt"), "uncommitted work\n").unwrap();
        (main_repo, worktree)
    }

    /// Make the checkout's index unreadable, so neither gix nor git can say
    /// whether it is dirty.
    fn break_worktree_index(main_repo: &Path, name: &str) {
        let index = main_repo
            .join(".git")
            .join("worktrees")
            .join(name)
            .join("index");
        std::fs::remove_file(&index).unwrap();
        std::fs::create_dir(&index).unwrap();
    }

    #[test]
    fn close_refuses_a_checkout_whose_dirty_state_cannot_be_read() {
        let fixture = TestRepo::new();
        let (main_repo, worktree) = dirty_linked_worktree(&fixture);

        assert_eq!(close_dirty_state(path_str(&worktree)), Ok(true));

        break_worktree_index(&main_repo, "worktree");

        // The boolean the close path used to read: it says "dirty", which the
        // caller turns into `git worktree remove --force`.
        assert!(okena_git::has_uncommitted_changes(&worktree));
        let error = close_dirty_state(path_str(&worktree))
            .expect_err("an unreadable status must not decide a force-remove");
        assert!(error.contains("could not determine"), "{error}");
    }

    #[test]
    fn preflight_refuses_a_checkout_whose_dirty_state_cannot_be_read() {
        let fixture = TestRepo::new();
        let (main_repo, worktree) = dirty_linked_worktree(&fixture);
        let verified_worktree =
            okena_git::verify_linked_worktree_fresh(&main_repo, &worktree).unwrap();
        let plan = WorktreeRemovalPlan {
            project_id: "p1".to_string(),
            root_project_id: "main".to_string(),
            worktree_path: worktree.clone(),
            main_repo_path: main_repo.to_string_lossy().into_owned(),
            target: WorktreeRemovalTarget::Linked(verified_worktree),
            branch: "feature".to_string(),
            project_hooks: HooksConfig::default(),
            project_name: "Project".to_string(),
            project_path: worktree.to_string_lossy().into_owned(),
            folder_id: None,
            folder_name: None,
        };

        break_worktree_index(&main_repo, "worktree");

        let error = plan
            .preflight_remove(false)
            .expect_err("an unreadable status must block removal");
        assert!(error.contains("could not determine"), "{error}");
        // An explicit force is the user's own decision and still passes.
        assert_eq!(plan.preflight_remove(true), Ok(()));
    }
}

/// Removal must refuse before it stops anything. Every process here is a child
/// of the test, in a temporary directory.
#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod removal_order_tests {
    use super::{WorktreeRemovalPlan, WorktreeRemovalTarget};
    use crate::settings::HooksConfig;
    use okena_terminal::process_sweep::ProtectedNames;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command};

    struct Fixture {
        root: PathBuf,
        children: Vec<Child>,
    }

    impl Fixture {
        /// `main`, its linked worktree `worktree`, and an unrelated `other`.
        fn new() -> Self {
            let root = std::env::temp_dir()
                .join(format!("okena-removal-order-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(root.join("other")).unwrap();
            // A symlinked temp dir (macOS) must not hide a cwd comparison.
            let root = std::fs::canonicalize(root).unwrap();
            let fixture = Self {
                root,
                children: Vec::new(),
            };
            fixture.git("", &["init", "-q", "-b", "main", "main"]);
            for (key, value) in [
                ("user.email", "okena@example.invalid"),
                ("user.name", "Okena Test"),
                ("commit.gpgsign", "false"),
            ] {
                fixture.git("main", &["config", key, value]);
            }
            fixture.git("main", &["commit", "-q", "--allow-empty", "-m", "base"]);
            fixture.git(
                "main",
                &["worktree", "add", "-q", "-b", "feature", "../worktree"],
            );
            fixture
        }

        fn path(&self, name: &str) -> PathBuf {
            self.root.join(name)
        }

        fn git(&self, cwd: &str, args: &[&str]) {
            let output = Command::new("git")
                .args(args)
                .current_dir(self.path(cwd))
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }

        /// `sleep` in `dir` without a controlling terminal, so that nothing
        /// but the order of the checks protects it.
        fn spawn_in(&mut self, dir: &Path) -> usize {
            use std::os::unix::process::CommandExt;
            let mut command = Command::new("sleep");
            command.arg("60").current_dir(dir);
            // SAFETY: `setsid` is async-signal-safe and touches no Rust state.
            unsafe {
                command.pre_exec(|| {
                    libc::setsid();
                    Ok(())
                });
            }
            self.children.push(command.spawn().expect("spawn sleep"));
            self.children.len() - 1
        }

        fn is_running(&mut self, child: usize) -> bool {
            self.children[child].try_wait().unwrap().is_none()
        }

        fn plan(&self, target: WorktreeRemovalTarget) -> WorktreeRemovalPlan {
            WorktreeRemovalPlan {
                project_id: "p1".to_string(),
                root_project_id: "main".to_string(),
                worktree_path: self.path("worktree"),
                main_repo_path: self.path("main").to_string_lossy().into_owned(),
                target,
                branch: "feature".to_string(),
                project_hooks: HooksConfig::default(),
                project_name: "Project".to_string(),
                project_path: self.path("worktree").to_string_lossy().into_owned(),
                folder_id: None,
                folder_name: None,
            }
        }

        fn linked_plan(&self) -> WorktreeRemovalPlan {
            let verified =
                okena_git::verify_linked_worktree_fresh(&self.path("main"), &self.path("worktree"))
                    .unwrap();
            self.plan(WorktreeRemovalTarget::Linked(verified))
        }

        fn orphaned_plan(&self) -> WorktreeRemovalPlan {
            std::fs::remove_dir_all(self.path("main/.git/worktrees/worktree")).unwrap();
            let orphaned =
                okena_git::verify_orphaned_worktree(&self.path("main"), &self.path("worktree"))
                    .unwrap();
            self.plan(WorktreeRemovalTarget::Orphaned(orphaned))
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            for child in &mut self.children {
                let _ = child.kill();
                let _ = child.wait();
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// Every removal route: standard, forced and fast.
    fn removals(plan: &WorktreeRemovalPlan) -> [Result<(), String>; 3] {
        let protected = ProtectedNames::default();
        [
            plan.remove(false, &protected),
            plan.remove(true, &protected),
            plan.remove_fast(&protected)
                .map_err(|error| error.to_string()),
        ]
    }

    #[test]
    fn a_locked_worktree_is_refused_before_its_processes_are_stopped() {
        let mut fixture = Fixture::new();
        let plan = fixture.linked_plan();
        let child = fixture.spawn_in(&fixture.path("worktree"));
        fixture.git(
            "main",
            &["worktree", "lock", "--reason", "on a disk", "../worktree"],
        );

        let results = removals(&plan);
        assert!(fixture.is_running(child), "a refused removal stops nothing");
        for result in results {
            let error = result.expect_err("a locked worktree must stay");
            assert!(error.contains("locked (on a disk)"), "{error}");
        }
        assert!(
            plan.preflight_remove(true).is_err(),
            "known before teardown"
        );
        assert!(fixture.path("worktree").is_dir());

        // Nothing else protected the process or the checkout.
        fixture.git("main", &["worktree", "unlock", "../worktree"]);
        plan.remove_fast(&ProtectedNames::default()).unwrap();
        assert!(!fixture.is_running(child));
        assert!(!fixture.path("worktree").exists());
    }

    #[test]
    fn submodules_are_refused_without_force_before_processes_are_stopped() {
        let mut fixture = Fixture::new();
        fixture.git("other", &["init", "-q"]);
        for (key, value) in [("user.email", "a@example.invalid"), ("user.name", "A")] {
            fixture.git("other", &["config", key, value]);
        }
        fixture.git("other", &["config", "commit.gpgsign", "false"]);
        fixture.git("other", &["commit", "-q", "--allow-empty", "-m", "sub"]);
        fixture.git(
            "worktree",
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                "../other",
                "sub",
            ],
        );
        fixture.git("worktree", &["commit", "-q", "-m", "add a submodule"]);
        let plan = fixture.linked_plan();
        let child = fixture.spawn_in(&fixture.path("worktree"));
        let protected = ProtectedNames::default();

        let error = plan
            .remove(false, &protected)
            .expect_err("Git refuses a checkout with submodules");
        assert!(error.contains("submodules"), "{error}");
        assert!(fixture.is_running(child));

        // Without Git's `modules` directory the index still tells.
        let modules = fixture.path("main/.git/worktrees/worktree/modules");
        std::fs::rename(&modules, fixture.path("modules")).unwrap();
        let error = plan.preflight_remove(false).unwrap_err();
        assert!(error.contains("submodules"), "{error}");
        std::fs::rename(fixture.path("modules"), &modules).unwrap();

        plan.remove(true, &protected).unwrap();
        assert!(!fixture.is_running(child));
        assert!(!fixture.path("worktree").exists());
    }

    /// The checkout moves away while a hook runs and `replace` puts something
    /// else at its path.
    fn assert_replaced_checkout_is_refused(replace: fn(&Fixture)) {
        for orphaned in [false, true] {
            let mut fixture = Fixture::new();
            let plan = if orphaned {
                fixture.orphaned_plan()
            } else {
                fixture.linked_plan()
            };
            std::fs::rename(fixture.path("worktree"), fixture.path("moved")).unwrap();
            replace(&fixture);
            let child = fixture.spawn_in(&fixture.path("worktree"));

            let results = removals(&plan);
            assert!(fixture.is_running(child), "orphaned {orphaned}: stopped");
            assert!(results.iter().all(Result::is_err), "{results:?}");
            assert!(fixture.path("moved/.git").is_file(), "orphaned {orphaned}");
            assert!(fixture.path("worktree").exists(), "orphaned {orphaned}");
        }
    }

    #[test]
    fn a_checkout_replaced_by_a_directory_is_refused_before_processes_are_stopped() {
        assert_replaced_checkout_is_refused(|fixture| {
            std::fs::create_dir(fixture.path("worktree")).unwrap()
        });
    }

    #[test]
    fn a_checkout_replaced_by_a_symlink_elsewhere_is_refused_before_processes_are_stopped() {
        assert_replaced_checkout_is_refused(|fixture| {
            std::os::unix::fs::symlink(fixture.path("other"), fixture.path("worktree")).unwrap()
        });
    }

    #[test]
    fn a_checkout_replaced_by_a_symlink_to_itself_is_refused_before_processes_are_stopped() {
        assert_replaced_checkout_is_refused(|fixture| {
            std::os::unix::fs::symlink(fixture.path("moved"), fixture.path("worktree")).unwrap()
        });
    }

    #[test]
    fn a_checkout_created_again_at_the_same_path_is_refused() {
        let mut fixture = Fixture::new();
        fixture.git("main", &["branch", "second"]);
        let plan = fixture.linked_plan();
        fixture.git("main", &["worktree", "remove", "../worktree"]);

        // ext4 gives a freed inode to one of the next new entries. Unless the
        // plan keeps the deleted directory open, that can be the new checkout,
        // which then passes for the old one.
        #[cfg(target_os = "linux")]
        {
            let deleted = format!("{} (deleted)", fixture.path("worktree").display());
            let held = std::fs::read_dir("/proc/self/fd")
                .unwrap()
                .flatten()
                .filter_map(|fd| std::fs::read_link(fd.path()).ok())
                .any(|target| target == Path::new(&deleted));
            assert!(held, "the plan holds the deleted checkout");
        }

        fixture.git("main", &["worktree", "add", "-q", "../worktree", "second"]);
        let child = fixture.spawn_in(&fixture.path("worktree"));
        assert!(plan.preflight_remove(true).is_err(), "before teardown");
        let results = removals(&plan);
        assert!(fixture.is_running(child), "a refused removal stops nothing");
        assert!(results.iter().all(Result::is_err), "{results:?}");
        assert!(fixture.path("worktree/.git").is_file());
    }

    #[test]
    fn submodules_that_cannot_be_ruled_out_are_refused() {
        let fixture = Fixture::new();
        let WorktreeRemovalTarget::Linked(verified) = fixture.linked_plan().target else {
            panic!("a linked plan");
        };
        verified.check_no_submodules().unwrap();
        std::fs::write(
            fixture.path("main/.git/worktrees/worktree/index"),
            "not an index ".repeat(8),
        )
        .unwrap();
        assert!(verified.check_no_submodules().is_err());
    }
}

#[cfg(test)]
mod worktree_parent_tests {
    use super::{WorktreePlacement, canonical_path};
    use crate::context::WorkspaceCx;
    use crate::state::{FolderData, LayoutNode, ProjectData, WindowId, Workspace, WorkspaceData};
    use okena_hooks::{HookMonitor, HookRunner};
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

    /// A scratch directory removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("okena-wt-parent-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            // Git for Windows rejects verbatim paths as worktree and clone arguments.
            Self(dunce::canonicalize(&dir).expect("resolve fixture root"))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn git(cwd: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(cwd)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@test")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@test")
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// `<scratch>/repo` on `main` with one commit, and `packages/{a,b}`.
    fn repo(scratch: &Scratch) -> PathBuf {
        let repo = scratch.0.join("repo");
        std::fs::create_dir_all(repo.join("packages/a")).unwrap();
        std::fs::create_dir_all(repo.join("packages/b")).unwrap();
        std::fs::write(repo.join("packages/a/f"), "a").unwrap();
        std::fs::write(repo.join("packages/b/f"), "b").unwrap();
        git(&repo, &["init", "-b", "main"]);
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "init"]);
        repo
    }

    fn worktree(repo: &Path, path: &Path, branch: &str) {
        git(
            repo,
            &["worktree", "add", path.to_str().unwrap(), "-b", branch],
        );
    }

    fn project(id: &str, path: &Path) -> ProjectData {
        ProjectData {
            id: id.to_string(),
            name: id.to_string(),
            path: path.to_string_lossy().into_owned(),
            layout: Some(LayoutNode::new_terminal()),
            terminal_names: Default::default(),
            status: None,
            hidden_terminals: Default::default(),
            worktree_info: None,
            worktree_ids: Vec::new(),
            default_shell: None,
            folder_color: Default::default(),
            hooks: Default::default(),
            connection_id: None,
            service_terminals: Default::default(),
            agent_sessions: Default::default(),
            hook_terminals: Default::default(),
            pinned: false,
            last_activity_at: None,
            is_creating: false,
            is_closing: false,
            creating_progress: None,
        }
    }

    fn workspace(projects: Vec<ProjectData>) -> Workspace {
        let mut data = WorkspaceData::empty();
        data.project_order = projects.iter().map(|p| p.id.clone()).collect();
        data.projects = projects;
        Workspace::new(data)
    }

    fn nest_parent(placement: &WorktreePlacement) -> Option<&str> {
        match placement {
            WorktreePlacement::Nest { parent_id, .. } => Some(parent_id),
            _ => None,
        }
    }

    fn top_level_reason(placement: WorktreePlacement) -> String {
        match placement {
            WorktreePlacement::TopLevel { reason } => reason,
            other => panic!("expected TopLevel, got {other:?}"),
        }
    }

    #[test]
    fn a_linked_worktree_nests_under_the_project_of_its_main_checkout() {
        let scratch = Scratch::new();
        let repo = repo(&scratch);
        let wt = scratch.0.join("wt-feat");
        worktree(&repo, &wt, "feat");
        let other = Scratch::new();
        let unrelated = self::repo(&other);
        let mut ws = workspace(vec![project("other", &unrelated), project("parent", &repo)]);

        let placement = ws.worktree_placement(&wt);
        let WorktreePlacement::Nest { parent_id, found } = placement.clone() else {
            panic!("expected Nest, got {placement:?}");
        };
        assert_eq!(parent_id, "parent");
        assert_eq!(found.branch, "feat");
        assert_eq!(found.project_path, canonical_path(&wt).to_string_lossy());

        let id = ws
            .add_found_worktree(found, &parent_id, WindowId::Main)
            .expect("add the nested worktree");
        ws.add_to_worktree_ids(&parent_id, &id);
        let row = ws.project(&id).unwrap();
        assert_eq!(
            row.worktree_info.as_ref().unwrap().parent_project_id,
            "parent"
        );
        assert_eq!(ws.project("parent").unwrap().worktree_ids, vec![id.clone()]);
        assert!(!ws.data().project_order.contains(&id));

        // The same checkout again is refused, not added twice.
        let WorktreePlacement::Nest { found, .. } = ws.worktree_placement(&wt) else {
            panic!("still a nestable path");
        };
        assert!(
            ws.add_found_worktree(found, "parent", WindowId::Main)
                .is_err()
        );
    }

    #[test]
    fn paths_outside_a_linked_worktree_are_not_nested() {
        let scratch = Scratch::new();
        let repo = repo(&scratch);
        let ws = workspace(vec![project("parent", &repo)]);

        assert_eq!(ws.worktree_placement(&repo), WorktreePlacement::NotLinked);
        assert_eq!(
            ws.worktree_placement(&repo.join("packages/a")),
            WorktreePlacement::NotLinked
        );
        assert_eq!(
            ws.worktree_placement(&scratch.0),
            WorktreePlacement::NotLinked
        );
    }

    #[test]
    fn a_worktree_inside_the_main_checkout_still_nests_as_a_worktree() {
        let scratch = Scratch::new();
        let repo = repo(&scratch);
        let inner = repo.join(".worktrees").join("feat");
        worktree(&repo, &inner, "feat");
        let ws = workspace(vec![project("parent", &repo)]);

        let placement = ws.worktree_placement(&inner);
        assert_eq!(nest_parent(&placement), Some("parent"), "{placement:?}");
        let WorktreePlacement::Nest { found, .. } = placement else {
            unreachable!()
        };
        assert_eq!(
            found.worktree_path,
            canonical_path(&inner).to_string_lossy()
        );
    }

    #[test]
    fn without_a_project_for_the_main_checkout_the_worktree_stays_top_level() {
        let scratch = Scratch::new();
        let repo = repo(&scratch);
        let wt = scratch.0.join("wt-feat");
        let sibling = scratch.0.join("wt-other");
        worktree(&repo, &wt, "feat");
        worktree(&repo, &sibling, "other");

        // Parent not added yet.
        let ws = workspace(Vec::new());
        assert!(top_level_reason(ws.worktree_placement(&wt)).contains("no project"));

        // A sibling linked worktree added on its own is no parent: it is not
        // the main checkout.
        let ws = workspace(vec![project("sibling", &sibling)]);
        assert!(top_level_reason(ws.worktree_placement(&wt)).contains("no project"));

        // Nor is a worktree row of the same repository.
        let mut row = project("row", &sibling);
        row.worktree_info = Some(crate::state::WorktreeMetadata {
            parent_project_id: "gone".to_string(),
            color_override: None,
            custom_name: false,
            main_repo_path: repo.to_string_lossy().into_owned(),
            worktree_path: sibling.to_string_lossy().into_owned(),
            branch_name: "other".to_string(),
        });
        let ws = workspace(vec![row]);
        assert!(top_level_reason(ws.worktree_placement(&wt)).contains("no project"));
    }

    #[test]
    fn a_worktree_of_a_bare_repository_or_on_a_detached_head_stays_top_level() {
        let scratch = Scratch::new();
        let source = repo(&scratch);
        let bare = scratch.0.join("bare.git");
        git(
            &scratch.0,
            &[
                "clone",
                "--bare",
                source.to_str().unwrap(),
                bare.to_str().unwrap(),
            ],
        );
        let main = scratch.0.join("bare-main");
        git(&bare, &["worktree", "add", main.to_str().unwrap(), "main"]);
        let feat = scratch.0.join("bare-feat");
        worktree(&bare, &feat, "feat");
        let mut ws = workspace(vec![project("main", &main), project("feat", &feat)]);
        assert!(top_level_reason(ws.worktree_placement(&feat)).contains("bare"));
        let refused = ws
            .set_project_parent("feat", Some("main"), &mut TestCx)
            .expect_err("a bare repository has no main checkout to nest under");
        assert!(refused.contains("is bare"), "{refused}");

        let detached = scratch.0.join("detached");
        git(
            &source,
            &[
                "worktree",
                "add",
                "--detach",
                detached.to_str().unwrap(),
                "main",
            ],
        );
        let ws = workspace(vec![project("parent", &source)]);
        assert!(top_level_reason(ws.worktree_placement(&detached)).contains("detached HEAD"));
    }

    #[test]
    fn a_monorepo_worktree_nests_under_the_package_at_the_same_or_an_enclosing_directory() {
        let scratch = Scratch::new();
        let repo = repo(&scratch);
        let wt = scratch.0.join("wt-feat");
        worktree(&repo, &wt, "feat");
        std::fs::create_dir_all(wt.join("packages/c")).unwrap();
        let with_root = workspace(vec![
            project("b", &repo.join("packages/b")),
            project("root", &repo),
            project("a", &repo.join("packages/a")),
        ]);
        assert_eq!(
            nest_parent(&with_root.worktree_placement(&wt)),
            Some("root")
        );
        assert_eq!(
            nest_parent(&with_root.worktree_placement(&wt.join("packages/c"))),
            Some("root"),
            "the project enclosing the path, not a sibling package"
        );
        assert_eq!(
            nest_parent(&with_root.worktree_placement(&wt.join("packages/a"))),
            Some("a")
        );

        let ws = workspace(vec![
            project("b", &repo.join("packages/b")),
            project("a", &repo.join("packages/a")),
        ]);

        assert_eq!(
            nest_parent(&ws.worktree_placement(&wt.join("packages/a"))),
            Some("a")
        );
        assert_eq!(
            nest_parent(&ws.worktree_placement(&wt.join("packages/b"))),
            Some("b")
        );
        // No package at the checkout root: the first in sidebar order.
        let placement = ws.worktree_placement(&wt);
        assert_eq!(nest_parent(&placement), Some("b"));
        let WorktreePlacement::Nest { found, .. } = placement else {
            unreachable!()
        };
        assert_eq!(
            found.project_path,
            canonical_path(&wt).to_string_lossy(),
            "the path added stays"
        );
    }

    #[test]
    fn set_project_parent_moves_a_row_and_keeps_its_terminals() {
        let scratch = Scratch::new();
        let repo = repo(&scratch);
        let wt = scratch.0.join("wt-feat");
        worktree(&repo, &wt, "feat");
        let mut ws = workspace(vec![
            project("parent", &repo),
            project("other", &scratch.0),
            project("wt", &wt),
        ]);
        ws.data.folders.push(FolderData {
            id: "folder".to_string(),
            name: "Folder".to_string(),
            project_ids: vec!["wt".to_string()],
            folder_color: Default::default(),
        });
        ws.data.project_order = vec!["parent".into(), "other".into(), "folder".into()];
        let layout = ws.project("wt").unwrap().layout.clone();

        ws.set_project_parent("wt", Some("parent"), &mut TestCx)
            .expect("nest the worktree");
        let row = ws.project("wt").unwrap();
        assert_eq!(row.layout, layout, "the layout and its terminal ids stay");
        let metadata = row.worktree_info.as_ref().unwrap();
        assert_eq!(metadata.parent_project_id, "parent");
        assert_eq!(metadata.branch_name, "feat");
        assert_eq!(
            metadata.worktree_path,
            canonical_path(&wt).to_string_lossy()
        );
        assert_eq!(metadata.main_repo_path, repo.to_string_lossy());
        assert_eq!(
            ws.project("parent").unwrap().worktree_ids,
            vec!["wt".to_string()]
        );
        assert!(!ws.data().project_order.contains(&"wt".to_string()));
        assert!(ws.data().folders[0].project_ids.is_empty());

        // Again under the same parent: nothing changes.
        ws.set_project_parent("wt", Some("parent"), &mut TestCx)
            .expect("no-op");
        assert_eq!(
            ws.project("parent").unwrap().worktree_ids,
            vec!["wt".to_string()]
        );

        ws.set_project_parent("wt", None, &mut TestCx)
            .expect("back to the top level");
        let row = ws.project("wt").unwrap();
        assert_eq!(row.layout, layout);
        assert!(row.worktree_info.is_none());
        assert!(ws.project("parent").unwrap().worktree_ids.is_empty());
        assert_eq!(
            ws.data().project_order,
            vec!["parent", "wt", "other", "folder"],
            "right after its old parent"
        );
    }

    #[test]
    fn set_project_parent_refuses_what_is_not_a_worktree_of_the_parent() {
        let scratch = Scratch::new();
        let repo = repo(&scratch);
        let wt = scratch.0.join("wt-feat");
        worktree(&repo, &wt, "feat");
        let other_scratch = Scratch::new();
        let other = self::repo(&other_scratch);
        let other_wt = other_scratch.0.join("wt-x");
        worktree(&other, &other_wt, "x");
        let detached = scratch.0.join("detached");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "--detach",
                detached.to_str().unwrap(),
                "main",
            ],
        );
        let nested = scratch.0.join("wt-nested");
        worktree(&repo, &nested, "nested");
        let mut ws = workspace(vec![
            project("parent", &repo),
            project("plain", &other),
            project("foreign", &other_wt),
            project("wt", &wt),
            project("detached", &detached),
            project("nested", &nested),
        ]);
        ws.set_project_parent("nested", Some("parent"), &mut TestCx)
            .expect("set up a worktree row");

        let refuse = |ws: &mut Workspace, project: &str, parent: &str| {
            ws.set_project_parent(project, Some(parent), &mut TestCx)
                .expect_err("must be refused")
        };
        assert!(refuse(&mut ws, "plain", "parent").contains("not in a linked git worktree"));
        assert!(refuse(&mut ws, "foreign", "parent").contains("the main checkout"));
        assert!(refuse(&mut ws, "wt", "plain").contains("the main checkout"));
        assert!(refuse(&mut ws, "wt", "wt").contains("its own parent"));
        assert!(refuse(&mut ws, "wt", "nested").contains("itself a worktree"));
        assert!(refuse(&mut ws, "wt", "foreign").contains("the main checkout"));
        assert!(refuse(&mut ws, "detached", "parent").contains("detached HEAD"));
        assert!(refuse(&mut ws, "parent", "plain").contains("worktree(s) of its own"));
        assert!(refuse(&mut ws, "wt", "missing").contains("project not found"));
        ws.mark_creating_project("wt");
        assert!(refuse(&mut ws, "wt", "parent").contains("being created or closed"));

        assert!(
            ws.project("wt").unwrap().worktree_info.is_none(),
            "nothing moved"
        );
        assert_eq!(
            ws.project("parent").unwrap().worktree_ids,
            vec!["nested".to_string()]
        );
    }

    #[test]
    fn a_row_orphaned_by_its_parent_goes_back_to_the_top_level_once() {
        let scratch = Scratch::new();
        let repo = repo(&scratch);
        let wt = scratch.0.join("wt-feat");
        worktree(&repo, &wt, "feat");
        let mut ws = workspace(vec![project("parent", &repo), project("wt", &wt)]);
        ws.set_project_parent("wt", Some("parent"), &mut TestCx)
            .expect("nest");
        // What deleting the parent leaves: the row back in `project_order`,
        // still pointing at the parent that is gone.
        ws.data.projects.retain(|p| p.id != "parent");
        ws.data.project_order = vec!["wt".to_string()];

        ws.set_project_parent("wt", None, &mut TestCx)
            .expect("back to the top level");
        assert_eq!(ws.data().project_order, vec!["wt"]);
        assert!(ws.project("wt").unwrap().worktree_info.is_none());
    }

    #[test]
    fn a_moved_row_survives_a_save_and_load() {
        let scratch = Scratch::new();
        let repo = repo(&scratch);
        let wt = scratch.0.join("wt-feat");
        worktree(&repo, &wt, "feat");
        let mut ws = workspace(vec![project("parent", &repo), project("wt", &wt)]);
        ws.set_project_parent("wt", Some("parent"), &mut TestCx)
            .expect("nest");

        let json = serde_json::to_string(ws.data()).unwrap();
        let mut loaded: WorkspaceData = serde_json::from_str(&json).unwrap();
        crate::persistence::validate_workspace_data(
            &mut loaded,
            false,
            okena_terminal::session_backend::SessionBackend::None,
        );
        crate::persistence::sync_worktrees(&mut loaded);
        let loaded = Workspace::new(loaded);
        assert_eq!(loaded.data().project_order, vec!["parent"]);
        assert_eq!(loaded.project("parent").unwrap().worktree_ids, vec!["wt"]);
        // Branch and main repository are runtime fields, not persisted.
        let metadata = |ws: &Workspace| {
            let wt = ws.project("wt").unwrap().worktree_info.clone().unwrap();
            (wt.parent_project_id, wt.worktree_path, wt.custom_name)
        };
        assert_eq!(metadata(&loaded), metadata(&ws));
    }

    #[test]
    fn a_checked_out_branch_is_refused_with_how_to_use_its_checkout() {
        let scratch = Scratch::new();
        let repo = repo(&scratch);
        let untracked = scratch.0.join("wt-untracked");
        worktree(&repo, &untracked, "untracked");
        let tracked = scratch.0.join("wt-tracked");
        worktree(&repo, &tracked, "tracked");
        git(&repo, &["branch", "free"]);
        std::fs::create_dir_all(tracked.join("pkg")).unwrap();
        let ws = workspace(vec![
            project("parent", &repo),
            project("top", &tracked.join("pkg")),
        ]);
        let check =
            |branch: &str, create: bool| match okena_git::branch_in_use(&repo, branch, create) {
                Some(in_use) => Err(ws.branch_in_use_message("parent", &in_use)),
                None => Ok(()),
            };

        let main = check("main", false).unwrap_err();
        assert!(main.contains("'main' is already checked out"), "{main}");
        assert!(main.contains("main checkout"), "{main}");

        let error = check("untracked", true).unwrap_err();
        let git_path = dunce::simplified(&untracked)
            .to_string_lossy()
            .replace('\\', "/");
        assert!(
            error
                .replace('\\', "/")
                .contains(&format!("okena project add {git_path}")),
            "{error}"
        );

        let error = check("tracked", false).unwrap_err();
        assert!(
            error.contains("okena project set-parent top parent"),
            "{error}"
        );

        assert_eq!(check("free", false), Ok(()));
        assert_eq!(check("brand-new", true), Ok(()));

        std::fs::remove_dir_all(&untracked).unwrap();
        let error = check("untracked", false).unwrap_err();
        assert!(error.contains("git worktree prune"), "{error}");
    }
}
