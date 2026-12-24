//! Worktree operations: create / remove / list.

use std::path::{Path, PathBuf};
use std::time::Duration;

use okena_core::process::{command, safe_output};

use super::branch::get_default_branch;
use super::{head_branch_short, network_command, path_str, require_success};
use crate::error::{GitError, GitResult};

#[derive(Clone, Debug, PartialEq, Eq)]
enum FilesystemObjectIdentity {
    #[cfg(unix)]
    Unix { device: u64, inode: u64 },
    #[cfg(windows)]
    Windows { volume: u32, file: u64 },
    #[cfg(not(any(unix, windows)))]
    Canonical(PathBuf),
}

fn filesystem_object_identity(path: &Path) -> Option<FilesystemObjectIdentity> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;

        let metadata = std::fs::metadata(path).ok()?;
        Some(FilesystemObjectIdentity::Unix {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        use std::os::windows::io::AsRawHandle as _;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE,
            FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle,
        };

        // `Metadata::volume_serial_number`/`file_index` are still unstable
        // (rust-lang/rust#63010), so read the same fields straight from the
        // handle. Request no access rights and share every mode, so probing a
        // checkout never blocks the removal that follows; the handle closes at
        // the end of this scope.
        let directory = std::fs::OpenOptions::new()
            .access_mode(0)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .ok()?;

        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // Safety: the handle is open for the duration of the call and `info` is
        // a live, correctly sized out-parameter.
        if unsafe { GetFileInformationByHandle(directory.as_raw_handle(), &mut info) } == 0 {
            return None;
        }
        Some(FilesystemObjectIdentity::Windows {
            volume: info.dwVolumeSerialNumber,
            file: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        })
    }
    #[cfg(not(any(unix, windows)))]
    {
        std::fs::canonicalize(path)
            .ok()
            .map(FilesystemObjectIdentity::Canonical)
    }
}

/// A directory's filesystem identity, held open on Unix so that it cannot pass
/// to another directory: a deleted checkout's inode is reused at once when the
/// path is created again. Windows file ids carry a reuse counter instead, and
/// an open handle there would block the removal.
#[derive(Clone, Debug)]
struct PinnedDirectory {
    identity: FilesystemObjectIdentity,
    #[cfg(unix)]
    _handle: std::sync::Arc<std::fs::File>,
}

impl PinnedDirectory {
    #[cfg(unix)]
    fn open(path: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt as _;

        let handle = std::fs::File::open(path).ok()?;
        let metadata = handle.metadata().ok()?;
        Some(Self {
            identity: FilesystemObjectIdentity::Unix {
                device: metadata.dev(),
                inode: metadata.ino(),
            },
            _handle: std::sync::Arc::new(handle),
        })
    }

    #[cfg(not(unix))]
    fn open(path: &Path) -> Option<Self> {
        filesystem_object_identity(path).map(|identity| Self { identity })
    }
}

/// Freshly verified ownership of one linked worktree checkout.
///
/// This token is intentionally produced without the status-path repository
/// cache and carries the checkout directory's filesystem identity. Destructive
/// operations revalidate both before touching the path.
#[derive(Clone, Debug)]
pub struct VerifiedWorktree {
    parent_path: PathBuf,
    checkout_path: PathBuf,
    /// Where `checkout_path` led: a checkout moved away and replaced by a
    /// symlink to it keeps its identity, but not this.
    canonical_path: PathBuf,
    /// The checkout's `<common dir>/worktrees/<name>`.
    admin_dir: PathBuf,
    directory: PinnedDirectory,
}

impl VerifiedWorktree {
    pub fn checkout_path(&self) -> &Path {
        &self.checkout_path
    }

    pub fn parent_path(&self) -> &Path {
        &self.parent_path
    }

    /// Check again that the path still leads to the checkout that was verified.
    pub fn revalidate(&self) -> GitResult<()> {
        revalidate_verified_worktree(self)
    }

    /// Refuse a locked worktree, as `git worktree remove` does even with one
    /// `--force`.
    pub fn check_unlocked(&self) -> GitResult<()> {
        let reason = match std::fs::read(self.admin_dir.join("locked")) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(unsafe_worktree(
                    &self.checkout_path,
                    format!("could not tell whether the worktree is locked: {error}"),
                ));
            }
            Ok(reason) => String::from_utf8_lossy(&reason).trim().to_string(),
        };
        let reason = if reason.is_empty() {
            String::new()
        } else {
            format!(" ({reason})")
        };
        Err(unsafe_worktree(
            &self.checkout_path,
            format!("the worktree is locked{reason}; run `git worktree unlock` on it first"),
        ))
    }

    /// Refuse a checkout with populated submodules, by the same rule as
    /// `git worktree remove` without `--force`.
    pub fn check_no_submodules(&self) -> GitResult<()> {
        let refused = || {
            Err(unsafe_worktree(
                &self.checkout_path,
                "the worktree contains submodules; pass force=true to remove it",
            ))
        };
        if self.admin_dir.join("modules").is_dir() {
            return refused();
        }
        let root = path_str(&self.checkout_path)?;
        let output = safe_output(command("git").args(["-C", root, "ls-files", "--stage", "-z"]))?;
        if !output.status.success() {
            return Err(unsafe_worktree(
                &self.checkout_path,
                format!(
                    "could not tell whether the worktree contains submodules: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ),
            ));
        }
        // `<mode> <object> <stage>\t<path>`; mode 160000 is a submodule.
        let populated = output
            .stdout
            .split(|byte| *byte == 0)
            .filter(|entry| entry.starts_with(b"160000 "))
            .filter_map(|entry| entry.splitn(2, |byte| *byte == b'\t').nth(1))
            .any(|path| {
                gix::path::try_from_byte_slice(path)
                    .is_ok_and(|path| self.checkout_path.join(path).join(".git").exists())
            });
        if populated { refused() } else { Ok(()) }
    }
}

fn canonical_checkout(path: &Path) -> GitResult<PathBuf> {
    std::fs::canonicalize(path)
        .map_err(|error| unsafe_worktree(path, format!("checkout cannot be resolved: {error}")))
}

fn unsafe_worktree(path: &Path, reason: impl Into<String>) -> GitError {
    GitError::UnsafeWorktree {
        path: path.to_path_buf(),
        reason: reason.into(),
    }
}

fn fresh_repo(path: &Path) -> GitResult<gix::Repository> {
    // No status walk on this handle: one needs `gix_helpers::open`'s filter config.
    gix::ThreadSafeRepository::discover(path)
        .map(|repository| repository.to_thread_local())
        .map_err(|error| unsafe_worktree(path, format!("repository discovery failed: {error}")))
}

/// Verify from fresh filesystem and Git metadata that `checkout_path` is a
/// linked worktree registered by `parent_path`.
pub fn verify_linked_worktree_fresh(
    parent_path: &Path,
    checkout_path: &Path,
) -> GitResult<VerifiedWorktree> {
    let parent_repo = fresh_repo(parent_path)?;
    let checkout_repo = fresh_repo(checkout_path)?;
    let checkout_root = checkout_repo
        .workdir()
        .ok_or_else(|| unsafe_worktree(checkout_path, "checkout repository has no work directory"))?
        .to_path_buf();
    let directory = PinnedDirectory::open(&checkout_root).ok_or_else(|| {
        unsafe_worktree(
            &checkout_root,
            "checkout filesystem identity is unavailable",
        )
    })?;
    let parent_common = filesystem_object_identity(parent_repo.common_dir()).ok_or_else(|| {
        unsafe_worktree(parent_path, "parent Git directory identity is unavailable")
    })?;
    let checkout_common =
        filesystem_object_identity(checkout_repo.common_dir()).ok_or_else(|| {
            unsafe_worktree(
                checkout_path,
                "checkout Git directory identity is unavailable",
            )
        })?;
    if parent_common != checkout_common {
        return Err(unsafe_worktree(
            checkout_path,
            "checkout does not belong to the parent repository",
        ));
    }

    let registered = parent_repo
        .worktrees()
        .map_err(|error| {
            unsafe_worktree(parent_path, format!("linked worktree list failed: {error}"))
        })?
        .into_iter()
        .filter_map(|proxy| proxy.base().ok())
        .filter_map(|path| filesystem_object_identity(&path))
        .any(|registered| registered == directory.identity);
    if !registered {
        return Err(unsafe_worktree(
            checkout_path,
            "checkout is not registered as a linked worktree",
        ));
    }

    Ok(VerifiedWorktree {
        parent_path: parent_path.to_path_buf(),
        canonical_path: canonical_checkout(&checkout_root)?,
        admin_dir: checkout_repo.git_dir().to_path_buf(),
        checkout_path: checkout_root,
        directory,
    })
}

fn revalidate_verified_worktree(verified: &VerifiedWorktree) -> GitResult<()> {
    let current = verify_linked_worktree_fresh(&verified.parent_path, &verified.checkout_path)?;
    if current.directory.identity != verified.directory.identity
        || current.canonical_path != verified.canonical_path
    {
        return Err(unsafe_worktree(
            &verified.checkout_path,
            "checkout directory identity changed",
        ));
    }
    Ok(())
}

/// A checkout Git no longer tracks: its `.git` file still points at
/// `<parent common dir>/worktrees/<name>`, but that metadata entry was pruned
/// while the checkout survived on disk. Git then refuses `worktree remove`, and
/// [`verify_linked_worktree_fresh`] refuses to vouch for it, so the checkout
/// cannot be cleaned up through [`VerifiedWorktree`] at all.
///
/// This token is the only way to delete a checkout Git does not vouch for, so
/// its verification is deliberately narrow — see [`verify_orphaned_worktree`].
#[derive(Clone, Debug)]
pub struct OrphanedWorktree {
    parent_path: PathBuf,
    checkout_path: PathBuf,
    /// See [`VerifiedWorktree`].
    canonical_path: PathBuf,
    /// The pruned `<parent common dir>/worktrees/<name>` the `.git` file names.
    gitdir: PathBuf,
    directory: PinnedDirectory,
}

impl OrphanedWorktree {
    pub fn checkout_path(&self) -> &Path {
        &self.checkout_path
    }

    pub fn parent_path(&self) -> &Path {
        &self.parent_path
    }

    /// Check again that the path still leads to the checkout that was verified.
    pub fn revalidate(&self) -> GitResult<()> {
        revalidate_orphaned_worktree(self)
    }
}

/// Verify that `checkout_path` is an orphaned linked worktree of `parent_path`.
///
/// Every condition must hold, because success authorizes deleting a directory
/// Git will not vouch for:
/// - the parent is a healthy repository;
/// - `<checkout_path>/.git` is a regular file (a directory means a standalone
///   repository, which is never ours to delete);
/// - it names a gitdir under that parent's own `worktrees/` directory — this is
///   what proves the checkout belonged to *this* repo;
/// - that gitdir is **missing**, which is exactly what orphaned it. A live entry
///   means the checkout is healthy and must go through the standard path.
///
/// `checkout_path` must be the checkout root recorded for the worktree; this
/// never searches for one, so a wrong path fails instead of resolving to a
/// neighbouring repository.
pub fn verify_orphaned_worktree(
    parent_path: &Path,
    checkout_path: &Path,
) -> GitResult<OrphanedWorktree> {
    let parent_repo = fresh_repo(parent_path)?;

    let pointer_path = checkout_path.join(".git");
    let pointer_metadata = std::fs::symlink_metadata(&pointer_path).map_err(|error| {
        unsafe_worktree(checkout_path, format!("`.git` is unreadable: {error}"))
    })?;
    if !pointer_metadata.is_file() {
        return Err(unsafe_worktree(
            checkout_path,
            "`.git` is not a linked worktree pointer file",
        ));
    }
    let pointer = std::fs::read_to_string(&pointer_path).map_err(|error| {
        unsafe_worktree(
            checkout_path,
            format!("`.git` pointer is unreadable: {error}"),
        )
    })?;
    let recorded = pointer
        .lines()
        .find_map(|line| line.trim().strip_prefix("gitdir:"))
        .map(str::trim)
        .filter(|recorded| !recorded.is_empty())
        .ok_or_else(|| unsafe_worktree(checkout_path, "`.git` pointer names no gitdir"))?;
    let recorded = Path::new(recorded);
    let gitdir = if recorded.is_absolute() {
        crate::repository::normalize_path(recorded)
    } else {
        crate::repository::normalize_path(&checkout_path.join(recorded))
    };

    if gitdir.exists() {
        return Err(unsafe_worktree(
            checkout_path,
            "checkout is still registered with Git; remove it the standard way",
        ));
    }

    let worktrees_dir = gitdir
        .parent()
        .filter(|dir| dir.file_name() == Some(std::ffi::OsStr::new("worktrees")))
        .ok_or_else(|| {
            unsafe_worktree(
                checkout_path,
                "`.git` pointer names no linked worktree entry",
            )
        })?;
    let common_dir = worktrees_dir
        .parent()
        .ok_or_else(|| unsafe_worktree(checkout_path, "`.git` pointer names no Git directory"))?;
    if path_identity(common_dir) != path_identity(parent_repo.common_dir()) {
        return Err(unsafe_worktree(
            checkout_path,
            "checkout does not belong to the parent repository",
        ));
    }

    let directory = PinnedDirectory::open(checkout_path).ok_or_else(|| {
        unsafe_worktree(checkout_path, "checkout filesystem identity is unavailable")
    })?;

    Ok(OrphanedWorktree {
        parent_path: parent_path.to_path_buf(),
        checkout_path: checkout_path.to_path_buf(),
        canonical_path: canonical_checkout(checkout_path)?,
        gitdir,
        directory,
    })
}

fn revalidate_orphaned_worktree(orphaned: &OrphanedWorktree) -> GitResult<()> {
    let current = verify_orphaned_worktree(&orphaned.parent_path, &orphaned.checkout_path)?;
    if current.directory.identity != orphaned.directory.identity
        || current.canonical_path != orphaned.canonical_path
        || current.gitdir != orphaned.gitdir
    {
        return Err(unsafe_worktree(
            &orphaned.checkout_path,
            "orphaned checkout changed since it was verified",
        ));
    }
    Ok(())
}

/// Delete an orphaned checkout Git refuses to remove, then prune stale metadata.
///
/// This is the fallback for a worktree the standard path cannot reach, so it
/// runs no dirty-state check — Git cannot run one on a checkout it does not
/// track. Callers must treat it as destructive and user-confirmed. The deletion
/// itself is as guarded as the verified path: same quarantine rename and same
/// identity recheck before anything is removed.
pub fn remove_orphaned_worktree(orphaned: &OrphanedWorktree) -> GitResult<()> {
    revalidate_orphaned_worktree(orphaned)?;
    quarantine_and_delete(
        &orphaned.checkout_path,
        &orphaned.directory.identity,
        &orphaned.parent_path,
        |path| std::fs::remove_dir_all(path),
    )
}

/// Remove only a directory that is absent, empty, or contains regular
/// `.DS_Store` files. This handles Finder metadata recreated after the verified
/// checkout was quarantined without ever deleting a replacement directory.
fn remove_benign_residual(path: &Path) -> std::io::Result<bool> {
    let entries = match std::fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error),
    };

    let mut ds_store_files = Vec::new();
    for entry in entries {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if entry.file_name() != ".DS_Store" || !file_type.is_file() || file_type.is_symlink() {
            return Ok(false);
        }
        ds_store_files.push(entry.path());
    }
    for ds_store in ds_store_files {
        match std::fs::remove_file(ds_store) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    match std::fs::remove_dir(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        // A concurrent Finder write is harmless only if a subsequent inspection
        // again proves the residual is exclusively benign metadata.
        Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => Ok(false),
        Err(error) => Err(error),
    }
}

fn cleanup_benign_residual(path: &Path) -> GitResult<()> {
    match remove_benign_residual(path) {
        Ok(true) => Ok(()),
        Ok(false) => Err(unsafe_worktree(
            path,
            "checkout path was recreated with non-benign content; preserved it",
        )),
        Err(source) => Err(GitError::RemoveFailed {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Refuse every existing target. An unregistered directory is not proof that
/// Okena owns its contents, so create must never remove it speculatively.
fn require_absent_worktree_target(target_path: &Path) -> GitResult<()> {
    if target_path.exists() {
        return Err(GitError::WorktreeExists {
            path: target_path.to_path_buf(),
        });
    }
    Ok(())
}

/// An existing ref to start a new branch from: the pushed copy when there is
/// one, else the local branch. `None` when the repository has neither — a
/// local-only repository never has `origin/<branch>` to base anything on.
fn resolve_start_ref(repo_path: &Path, branch: &str) -> Option<String> {
    let repo = crate::gix_helpers::open(repo_path)?;
    if repo
        .find_reference(&format!("refs/remotes/origin/{branch}"))
        .is_ok()
    {
        return Some(format!("origin/{branch}"));
    }
    repo.find_reference(&format!("refs/heads/{branch}"))
        .is_ok()
        .then(|| branch.to_string())
}

/// Freshen the default branch, then resolve what a new branch starts from.
fn fetch_and_resolve_start_ref(repo_path: &Path, repo_str: &str) -> Option<String> {
    let default_branch = get_default_branch(repo_path)?;
    let _ =
        safe_output(network_command().args(["-C", repo_str, "fetch", "origin", &default_branch]));
    resolve_start_ref(repo_path, &default_branch)
}

/// The branch `--new-branch <branch>` should attach instead of creating one:
/// the local branch when it exists, else a new local branch tracking
/// `origin/<branch>` when only that exists. `None` when neither exists.
fn existing_branch_for_new(
    repo_path: &Path,
    branch: &str,
) -> Option<(BranchAttachment, WorktreeBranch)> {
    let repo = crate::gix_helpers::open(repo_path)?;
    let is_ref = |full: String| repo.find_reference(&full).is_ok();
    if is_ref(format!("refs/heads/{branch}")) {
        return Some((
            BranchAttachment::Existing(branch.to_string()),
            WorktreeBranch::Existing,
        ));
    }
    is_ref(format!("refs/remotes/origin/{branch}")).then(|| {
        (
            BranchAttachment::TrackRemote {
                local: branch.to_string(),
                remote: format!("origin/{branch}"),
            },
            WorktreeBranch::TrackingRemote,
        )
    })
}

/// How a new worktree's branch was obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorktreeBranch {
    /// A new branch from the start point.
    Created,
    /// The existing local branch, as it is.
    Existing,
    /// A new local branch tracking the existing `origin/<branch>`.
    TrackingRemote,
}

/// How `git worktree add` attaches the new checkout.
enum BranchAttachment {
    /// Create `-b <branch>`, optionally from a resolved start ref.
    NewBranch(Option<String>),
    /// Check out an existing branch by name.
    Existing(String),
    /// Create a local branch tracking a remote-only selection.
    TrackRemote { local: String, remote: String },
}

/// Resolve a branch picked from a list that mixes local names with
/// remote-prefixed ones (`origin/feature`). Handing the remote ref straight to
/// `git worktree add` detaches HEAD, so it becomes a local tracking branch
/// instead; an existing local branch of that name wins, as it does in
/// `checkout_remote_branch`. Anything that is neither goes to git unchanged so
/// its own diagnostic reaches the user.
fn resolve_existing_branch(repo_path: &Path, branch: &str) -> GitResult<BranchAttachment> {
    let Some(repo) = crate::gix_helpers::open(repo_path) else {
        return Ok(BranchAttachment::Existing(branch.to_string()));
    };
    let is_ref = |full: String| repo.find_reference(&full).is_ok();
    if is_ref(format!("refs/heads/{branch}")) || !is_ref(format!("refs/remotes/{branch}")) {
        return Ok(BranchAttachment::Existing(branch.to_string()));
    }

    let local = branch.split_once('/').map_or("", |(_, rest)| rest);
    if local.is_empty() {
        return Err(GitError::InvalidRef(branch.to_string()));
    }
    crate::validate_git_ref(local)?;
    if is_ref(format!("refs/heads/{local}")) {
        return Ok(BranchAttachment::Existing(local.to_string()));
    }
    Ok(BranchAttachment::TrackRemote {
        local: local.to_string(),
        remote: branch.to_string(),
    })
}

/// Create a new worktree. `create_branch` creates the branch only when it
/// does not exist: an existing local branch is checked out as is, and a branch
/// that exists only as `origin/<branch>` becomes a local branch tracking it.
pub fn create_worktree(
    repo_path: &Path,
    branch: &str,
    target_path: &Path,
    create_branch: bool,
) -> GitResult<()> {
    crate::validate_git_ref(branch)?;
    require_absent_worktree_target(target_path)?;

    let repo_str = path_str(repo_path)?;
    let target_str = path_str(target_path)?;

    let attachment = if create_branch {
        existing_branch_for_new(repo_path, branch).map_or_else(
            || BranchAttachment::NewBranch(fetch_and_resolve_start_ref(repo_path, repo_str)),
            |(attachment, _)| attachment,
        )
    } else {
        resolve_existing_branch(repo_path, branch)?
    };
    add_worktree(repo_str, branch, target_str, &attachment)
}

/// Run `git worktree add` for `branch` resolved to `attachment`.
fn add_worktree(
    repo_str: &str,
    branch: &str,
    target_str: &str,
    attachment: &BranchAttachment,
) -> GitResult<()> {
    let mut args = vec!["-C", repo_str, "worktree", "add"];
    match attachment {
        BranchAttachment::NewBranch(start_point) => {
            // The start point is usually `origin/<default>`, and git records
            // a remote-tracking start point as the new branch's upstream
            // (`branch.autoSetupMerge`). Nothing has been pushed yet, so that
            // upstream would be the default branch: every lookup for "this
            // branch's pushed commit" would answer with the default branch's,
            // reporting its CI against a worktree that never triggered it.
            // `git push -u` records the real one when there is something to
            // record.
            if start_point.is_some() {
                args.push("--no-track");
            }
            args.push("-b");
            args.push(branch);
            args.push(target_str);
            if let Some(start_point) = start_point {
                args.push(start_point);
            }
        }
        BranchAttachment::Existing(name) => {
            args.push(target_str);
            args.push(name);
        }
        BranchAttachment::TrackRemote { local, remote } => {
            args.push("--track");
            args.push("-b");
            args.push(local);
            args.push(target_str);
            args.push(remote);
        }
    }

    if let BranchAttachment::Existing(name) = attachment
        && let Some(in_use) = branch_checkout(Path::new(repo_str), name)
    {
        return Err(GitError::BranchCheckedOut {
            branch: in_use.branch,
            path: in_use.checkout,
        });
    }

    let output = safe_output(command("git").args(&args))?;
    require_success(output)
}

/// A local branch checked out in one of a repository's worktrees.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchInUse {
    pub branch: String,
    pub checkout: PathBuf,
    /// The checkout is the repository's main one, not a linked worktree.
    pub main_checkout: bool,
}

/// The checkout (main or linked) that has the local `branch` checked out.
fn branch_checkout(repo_path: &Path, branch: &str) -> Option<BranchInUse> {
    let repo = crate::gix_helpers::open(repo_path)?;
    let in_use = |checkout: PathBuf, main_checkout| BranchInUse {
        branch: branch.to_string(),
        checkout,
        main_checkout,
    };
    if let Ok(main) = gix::open(repo.common_dir())
        && head_branch_short(&main).as_deref() == Some(branch)
        && let Some(workdir) = main.workdir()
    {
        return Some(in_use(workdir.to_path_buf(), true));
    }
    linked_worktrees_with_branch(&repo)
        .into_iter()
        .find(|(_, checked_out)| checked_out == branch)
        .map(|(path, _)| in_use(PathBuf::from(path), false))
}

/// The local branch a worktree add for `branch` would check out, when a
/// checkout has it already, resolved the way [`create_worktree`]
/// (`create_branch`) resolves it. `None` when the add would not collide.
pub fn branch_in_use(repo_path: &Path, branch: &str, create_branch: bool) -> Option<BranchInUse> {
    let attachment = if create_branch {
        existing_branch_for_new(repo_path, branch)?.0
    } else {
        resolve_existing_branch(repo_path, branch).ok()?
    };
    let BranchAttachment::Existing(name) = attachment else {
        return None;
    };
    branch_checkout(repo_path, &name)
}

/// A linked worktree's checkout, seen from a path inside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedWorktreeCheckout {
    /// The checkout's root directory.
    pub root: PathBuf,
    /// The repository's shared Git directory, canonical.
    pub common_dir: PathBuf,
    /// `None` on a detached HEAD.
    pub branch: Option<String>,
    /// The repository's main checkout; `None` for a bare repository.
    pub main_checkout: Option<PathBuf>,
}

/// The linked worktree `path` lies in, or `None` for a path outside Git, in
/// a main checkout or in a submodule (whose `.git` file points at its own
/// repository, not at a worktree of another one).
pub fn linked_worktree_checkout(path: &Path) -> Option<LinkedWorktreeCheckout> {
    let repo = crate::gix_helpers::open(path)?;
    let root = repo.workdir()?.to_path_buf();
    let canonical = |dir: &Path| std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let common_dir = canonical(repo.common_dir());
    if canonical(repo.git_dir()) == common_dir {
        return None;
    }
    let main_checkout = gix::open(repo.common_dir())
        .ok()
        .and_then(|main| main.workdir().map(Path::to_path_buf));
    Some(LinkedWorktreeCheckout {
        root,
        common_dir,
        branch: head_branch_short(&repo),
        main_checkout,
    })
}

/// Create a new worktree with an optional pre-fetched start point.
/// If `start_branch` is Some, creates `-b <branch> <target> <resolved start>`
/// without re-fetching (caller is expected to have fetched already); the start
/// ref resolves to `origin/<start_branch>` or, failing that, the local branch.
/// An existing `branch` ignores the start point: a local one is checked out as
/// is, one only on `origin` becomes a local branch tracking it.
pub fn create_worktree_with_start_point(
    repo_path: &Path,
    branch: &str,
    target_path: &Path,
    start_branch: Option<&str>,
) -> GitResult<WorktreeBranch> {
    crate::validate_git_ref(branch)?;
    if let Some(sb) = start_branch {
        crate::validate_git_ref(sb)?;
    }
    require_absent_worktree_target(target_path)?;

    let repo_str = path_str(repo_path)?;
    let target_str = path_str(target_path)?;

    let (attachment, kind) = existing_branch_for_new(repo_path, branch).unwrap_or_else(|| {
        (
            BranchAttachment::NewBranch(
                start_branch.and_then(|sb| resolve_start_ref(repo_path, sb)),
            ),
            WorktreeBranch::Created,
        )
    });
    add_worktree(repo_str, branch, target_str, &attachment).map(|()| kind)
}

/// Best-effort freshen a just-created worktree to the latest remote default:
/// `git fetch origin <default_branch>`, then fast-forward the worktree's branch
/// to `origin/<default_branch>` with `merge --ff-only`.
///
/// This lets the worktree window appear immediately (created from the LOCAL
/// `origin/<default>` with no blocking fetch) and then catch up to the true
/// remote tip in the background. `--ff-only` NEVER rewrites local work: if the
/// branch has diverged (a commit was made) or the tree is dirty in a conflicting
/// way, git declines and this is a safe no-op. All failures are non-fatal (the
/// worktree simply stays on the local base) — logged, not returned.
pub fn fetch_and_fast_forward(repo_path: &Path, worktree_path: &Path, default_branch: &str) {
    let (Ok(repo_str), Ok(wt_str)) = (path_str(repo_path), path_str(worktree_path)) else {
        return;
    };
    match safe_output(network_command().args(["-C", repo_str, "fetch", "origin", default_branch])) {
        Ok(out) if out.status.success() => {}
        Ok(out) => {
            log::warn!(
                "worktree freshen: fetch origin {default_branch} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
            return;
        }
        Err(e) => {
            log::warn!("worktree freshen: fetch origin {default_branch} failed: {e}");
            return;
        }
    }
    let start = format!("origin/{}", default_branch);
    match safe_output(command("git").args(["-C", wt_str, "merge", "--ff-only", &start])) {
        Ok(out) if out.status.success() => {}
        Ok(out) => log::info!(
            "worktree freshen: fast-forward to {start} skipped (branch diverged or dirty): {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ),
        Err(e) => log::warn!("worktree freshen: fast-forward merge failed: {e}"),
    }
}

/// Remove a worktree.
pub fn remove_worktree(verified: &VerifiedWorktree, force: bool) -> GitResult<()> {
    revalidate_verified_worktree(verified)?;
    let wt_str = path_str(&verified.checkout_path)?;

    let mut args = vec!["-C", wt_str, "worktree", "remove"];

    if force {
        args.push("--force");
    }

    args.push(wt_str);

    let output = safe_output(command("git").args(&args))?;
    require_success(output)
}

/// Fast worktree removal: quarantine the verified directory, delete it, and
/// prune stale worktree metadata.
/// Much faster than `git worktree remove` which does expensive status checks.
/// Only safe when the caller has already handled dirty state (stash/discard).
/// A locked worktree is refused, as by `git worktree remove`.
///
/// Note: `git worktree prune` removes ALL stale entries (not just the one we deleted).
/// This is safe because prune only acts on entries whose directories no longer exist,
/// and we only delete the single target directory before pruning.
pub fn remove_worktree_fast(verified: &VerifiedWorktree) -> GitResult<()> {
    remove_worktree_fast_with(verified, |path| std::fs::remove_dir_all(path))
}

fn remove_worktree_fast_with(
    verified: &VerifiedWorktree,
    remove_dir_all: impl FnMut(&Path) -> std::io::Result<()>,
) -> GitResult<()> {
    revalidate_verified_worktree(verified)?;
    verified.check_unlocked()?;
    quarantine_and_delete(
        &verified.checkout_path,
        &verified.directory.identity,
        &verified.parent_path,
        remove_dir_all,
    )
}

/// Prefix of the hidden directory a checkout is renamed to before deletion.
const QUARANTINE_PREFIX: &str = ".okena-removing-";

/// How many times a delete is attempted before the failure stands, and how long
/// to wait between attempts.
const DELETE_ATTEMPTS: usize = 4;
const DELETE_RETRY_DELAY: Duration = Duration::from_millis(150);

/// Whether a failed delete is worth another attempt.
///
/// `remove_dir_all` walks the tree and then removes the directory itself, so
/// anything that writes into the checkout during that walk (a watcher that
/// outlived the shell it was started from, Spotlight, Finder) leaves the final
/// `rmdir` reporting a directory that is not empty, with nothing actually
/// wrong. A permission error is not a race: it fails the same way every time,
/// and retrying only delays the report.
fn is_transient_delete_error(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::DirectoryNotEmpty
            | std::io::ErrorKind::ResourceBusy
            | std::io::ErrorKind::Interrupted
    )
}

/// Delete a directory, retrying while the failure looks like a race with
/// something still writing into it. An already absent directory is a success.
fn delete_with_retries(
    path: &Path,
    mut remove_dir_all: impl FnMut(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let mut attempt = 1;
    loop {
        match remove_dir_all(path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                if attempt >= DELETE_ATTEMPTS || !is_transient_delete_error(&error) {
                    return Err(error);
                }
                log::info!(
                    "worktree removal: delete of '{}' hit a transient failure ({error}), attempt {attempt} of {DELETE_ATTEMPTS}",
                    path.display()
                );
                std::thread::sleep(DELETE_RETRY_DELAY);
                attempt += 1;
            }
        }
    }
}

/// What a half-finished deletion left behind, as a clause to append to the
/// failure. Empty when the checkout is whole, or when git cannot say.
///
/// A delete removes as it walks, so a refusal part-way leaves the checkout
/// short of whatever went before it. Restoring the directory to its old path
/// makes the project openable again, but "the checkout remains" is only half
/// true, and the user has no reason to suspect the rest.
fn partial_checkout_note(worktree_path: &Path) -> String {
    let Ok(path) = path_str(worktree_path) else {
        return String::new();
    };
    let Ok(output) = safe_output(command("git").args(["-C", path, "status", "--porcelain"])) else {
        return String::new();
    };
    if !output.status.success() {
        return String::new();
    }
    let deleted = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.starts_with(" D") || line.starts_with("D "))
        .count();
    if deleted == 0 {
        return String::new();
    }
    format!(
        "; the deletion had already removed {deleted} tracked file(s) before it failed, \
         `git restore .` in the checkout puts them back (untracked files it removed are gone)"
    )
}

/// Rename the checkout aside, re-prove it is still the directory whose
/// `identity` was verified, delete it, then prune the parent's stale worktree
/// metadata. Shared by the verified and orphaned removal paths so both get the
/// same guarantees; the caller is responsible for the verification that
/// authorizes the deletion in the first place.
fn quarantine_and_delete(
    worktree_path: &Path,
    identity: &FilesystemObjectIdentity,
    parent_path: &Path,
    remove_dir_all: impl FnMut(&Path) -> std::io::Result<()>,
) -> GitResult<()> {
    let parent = worktree_path
        .parent()
        .ok_or_else(|| unsafe_worktree(worktree_path, "checkout directory has no parent"))?;
    let quarantine = parent.join(format!("{QUARANTINE_PREFIX}{}", uuid::Uuid::new_v4()));
    std::fs::rename(worktree_path, &quarantine).map_err(|source| GitError::RemoveFailed {
        path: worktree_path.to_path_buf(),
        source,
    })?;

    let quarantined_identity = filesystem_object_identity(&quarantine);
    if quarantined_identity.as_ref() != Some(identity) {
        let restore = if !worktree_path.exists() {
            std::fs::rename(&quarantine, worktree_path)
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "original checkout path was claimed during quarantine",
            ))
        };
        let reason = match restore {
            Ok(()) => "quarantined directory identity changed; original path restored".to_string(),
            Err(error) => format!(
                "quarantined directory identity changed; data preserved at '{}': {error}",
                quarantine.display()
            ),
        };
        return Err(unsafe_worktree(worktree_path, reason));
    }

    match delete_with_retries(&quarantine, remove_dir_all) {
        Ok(()) => {}
        Err(error) => {
            // `remove_dir_all` can have already removed the checkout and leave
            // only Finder metadata behind. Delete that narrow, verified class of
            // debris; otherwise restore the still-owned quarantine and fail closed.
            if let Err(cleanup_error) = cleanup_benign_residual(&quarantine) {
                log::warn!(
                    "worktree removal: quarantine at '{}' still holds the checkout: {cleanup_error}",
                    quarantine.display()
                );
                let source = match std::fs::rename(&quarantine, worktree_path) {
                    Ok(()) => std::io::Error::other(format!(
                        "{error}{}",
                        partial_checkout_note(worktree_path)
                    )),
                    Err(restore_error) => std::io::Error::new(
                        error.kind(),
                        format!(
                            "{error}; residual cleanup refused: {cleanup_error}; remaining checkout preserved at '{}'; restore failed: {restore_error}",
                            quarantine.display()
                        ),
                    ),
                };
                return Err(GitError::RemoveFailed {
                    path: worktree_path.to_path_buf(),
                    source,
                });
            }
        }
    }

    // A process such as Finder can recreate the old path after the atomic
    // quarantine. It is safe to delete only an empty directory or `.DS_Store`;
    // any other replacement is foreign data and must survive without pruning.
    cleanup_benign_residual(worktree_path)?;

    // Prune stale worktree entries from the main repo
    let main_str = path_str(parent_path)?;
    let output = safe_output(command("git").args(["-C", main_str, "worktree", "prune"]))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        log::warn!("git worktree prune warning: {}", stderr.trim());
    }

    Ok(())
}

/// Move a verified linked worktree and return a fresh token for its new root.
pub fn move_worktree(verified: &VerifiedWorktree, new_path: &Path) -> GitResult<VerifiedWorktree> {
    revalidate_verified_worktree(verified)?;
    require_absent_worktree_target(new_path)?;
    let parent = path_str(&verified.parent_path)?;
    let old = path_str(&verified.checkout_path)?;
    let new = path_str(new_path)?;
    let output = safe_output(command("git").args(["-C", parent, "worktree", "move", old, new]))?;
    require_success(output)?;

    match verify_linked_worktree_fresh(&verified.parent_path, new_path) {
        Ok(moved) => Ok(moved),
        Err(error) => {
            let rollback =
                safe_output(command("git").args(["-C", parent, "worktree", "move", new, old]))
                    .map_err(GitError::from)
                    .and_then(require_success);
            match rollback {
                Ok(()) => Err(error),
                Err(rollback_error) => Err(unsafe_worktree(
                    new_path,
                    format!(
                        "post-move verification failed: {error}; rollback failed: {rollback_error}"
                    ),
                )),
            }
        }
    }
}

/// List all worktrees in a repository (main + linked). Returns vec of
/// (path, branch_name) pairs; detached worktrees are omitted.
pub fn list_git_worktrees(repo_path: &Path) -> Vec<(String, String)> {
    let Some(repo) = crate::gix_helpers::open(repo_path) else {
        return vec![];
    };

    let mut result = Vec::new();

    // Main worktree: open via common_dir, which always resolves to the main
    // repository even when `repo_path` lives in a linked worktree. No status
    // walk on this handle: one needs `gix_helpers::open`'s filter config.
    if let Ok(main_repo) = gix::open(repo.common_dir())
        && let (Some(workdir), Some(branch)) = (main_repo.workdir(), head_branch_short(&main_repo))
    {
        result.push((workdir.to_string_lossy().into_owned(), branch));
    }

    result.extend(linked_worktrees_with_branch(&repo));
    result
}

/// Linked worktrees of a repository with their branch, the main worktree
/// excluded. Detached worktrees are skipped.
pub fn list_linked_git_worktrees(repo_path: &Path) -> Vec<(String, String)> {
    crate::gix_helpers::open(repo_path)
        .map(|repo| linked_worktrees_with_branch(&repo))
        .unwrap_or_default()
}

/// Linked worktrees from .git/worktrees/*.
fn linked_worktrees_with_branch(repo: &gix::Repository) -> Vec<(String, String)> {
    let Ok(worktrees) = repo.worktrees() else {
        return Vec::new();
    };
    let mut result = Vec::new();
    for proxy in worktrees {
        let Some(workdir) = proxy.base().ok() else {
            continue;
        };
        let Ok(wt_repo) = proxy.into_repo_with_possibly_inaccessible_worktree() else {
            continue;
        };
        if let Some(branch) = head_branch_short(&wt_repo) {
            result.push((workdir.to_string_lossy().into_owned(), branch));
        }
    }
    result
}

/// List the paths Git registers as linked worktrees for a repository.
/// The main worktree is intentionally excluded.
pub fn list_linked_worktree_paths(repo_path: &Path) -> Vec<PathBuf> {
    let Some(repo) = crate::gix_helpers::open(repo_path) else {
        return Vec::new();
    };
    // macOS exposes `/var` through `/private/var`. gix may report either spelling
    // for the main worktree, so compare existing paths by canonical filesystem
    // identity instead of lexical components. Missing paths retain the portable
    // lexical fallback used elsewhere in this module.
    let main_worktree = repo.workdir().map(path_identity);
    let Ok(worktrees) = repo.worktrees() else {
        return Vec::new();
    };
    worktrees
        .into_iter()
        .filter_map(|proxy| proxy.base().ok())
        .filter(|path| main_worktree.as_ref() != Some(&path_identity(path)))
        .collect()
}

fn path_identity(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| crate::repository::normalize_path(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::test_support::{git_in, init_temp_repo, repo_with_origin};
    use std::path::PathBuf;

    #[test]
    fn list_git_worktrees_returns_empty_for_invalid_path() {
        let path = PathBuf::from("/nonexistent/path/that/does/not/exist");
        assert!(list_git_worktrees(&path).is_empty());
    }

    #[test]
    fn list_git_worktrees_returns_main_plus_linked() {
        let (_tmp, repo) = init_temp_repo();
        let wt_tmp = tempfile::tempdir().expect("create worktree tempdir");
        let wt_path = wt_tmp.path().join("wt-feat");
        git_in(
            &repo,
            &["worktree", "add", wt_path.to_str().unwrap(), "-b", "feat"],
        );

        let mut entries = list_git_worktrees(&repo);
        entries.sort_by(|a, b| a.1.cmp(&b.1));
        let branches: Vec<&str> = entries.iter().map(|(_, b)| b.as_str()).collect();
        assert_eq!(branches, vec!["feat", "main"]);
    }

    #[test]
    fn list_linked_git_worktrees_leaves_out_the_main_checkout() {
        let (_tmp, repo) = init_temp_repo();
        let wt_tmp = tempfile::tempdir().expect("create worktree tempdir");
        let wt_path = wt_tmp.path().join("wt-feat");
        git_in(
            &repo,
            &["worktree", "add", wt_path.to_str().unwrap(), "-b", "feat"],
        );

        let entries = list_linked_git_worktrees(&repo);
        let branches: Vec<&str> = entries.iter().map(|(_, b)| b.as_str()).collect();
        assert_eq!(branches, vec!["feat"]);
        // Asked from inside the linked worktree, the answer is the same.
        assert_eq!(list_linked_git_worktrees(&wt_path), entries);
    }

    fn canonical(path: &Path) -> PathBuf {
        std::fs::canonicalize(path).expect("canonicalize test path")
    }

    #[test]
    fn linked_worktree_checkout_answers_only_inside_a_linked_worktree() {
        let (_tmp, repo) = init_temp_repo();
        let wt_tmp = tempfile::tempdir().expect("create worktree tempdir");
        let wt_path = wt_tmp.path().join("wt-feat");
        git_in(
            &repo,
            &["worktree", "add", wt_path.to_str().unwrap(), "-b", "feat"],
        );
        std::fs::create_dir(wt_path.join("sub")).unwrap();

        assert_eq!(linked_worktree_checkout(&repo), None, "main checkout");
        assert_eq!(linked_worktree_checkout(wt_tmp.path()), None, "outside git");

        let linked = linked_worktree_checkout(&wt_path).expect("linked worktree");
        assert_eq!(canonical(&linked.root), canonical(&wt_path));
        assert_eq!(linked.common_dir, canonical(&repo.join(".git")));
        assert_eq!(linked.branch.as_deref(), Some("feat"));
        assert_eq!(
            linked.main_checkout.as_deref().map(canonical),
            Some(canonical(&repo))
        );
        // A directory inside the checkout resolves to the same checkout.
        assert_eq!(linked_worktree_checkout(&wt_path.join("sub")), Some(linked));
    }

    #[test]
    fn linked_worktree_checkout_reports_a_detached_head_and_a_bare_repository() {
        let (_tmp, repo) = init_temp_repo();
        let bare_tmp = tempfile::tempdir().expect("create bare tempdir");
        let bare = bare_tmp.path().join("repo.git");
        git_in(
            &repo,
            &[
                "clone",
                "--bare",
                repo.to_str().unwrap(),
                bare.to_str().unwrap(),
            ],
        );
        let wt_path = bare_tmp.path().join("main");
        git_in(
            &bare,
            &["worktree", "add", wt_path.to_str().unwrap(), "main"],
        );
        let detached = bare_tmp.path().join("detached");
        git_in(
            &bare,
            &[
                "worktree",
                "add",
                "--detach",
                detached.to_str().unwrap(),
                "main",
            ],
        );

        let linked = linked_worktree_checkout(&wt_path).expect("worktree of a bare repo");
        assert_eq!(linked.common_dir, canonical(&bare));
        assert_eq!(linked.main_checkout, None, "a bare repository has none");
        assert_eq!(linked.branch.as_deref(), Some("main"));

        let detached = linked_worktree_checkout(&detached).expect("detached worktree");
        assert_eq!(detached.branch, None);
    }

    #[test]
    fn linked_worktree_checkout_ignores_a_submodule() {
        let (_tmp, repo) = init_temp_repo();
        let (_sub_tmp, sub_source) = init_temp_repo();
        git_in(
            &repo,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                sub_source.to_str().unwrap(),
                "sub",
            ],
        );
        assert!(repo.join("sub/.git").is_file(), "submodule has a .git file");
        assert_eq!(linked_worktree_checkout(&repo.join("sub")), None);
    }

    #[test]
    fn create_worktree_refuses_a_branch_checked_out_elsewhere() {
        let (_tmp, repo) = init_temp_repo();
        let wt_tmp = tempfile::tempdir().expect("create worktree tempdir");
        let feat = wt_tmp.path().join("wt-feat");
        git_in(
            &repo,
            &["worktree", "add", feat.to_str().unwrap(), "-b", "feat"],
        );
        git_in(&repo, &["branch", "free"]);

        let target = wt_tmp.path().join("again");
        match create_worktree(&repo, "main", &target, false) {
            Err(GitError::BranchCheckedOut { branch, path }) => {
                assert_eq!(branch, "main");
                assert_eq!(canonical(&path), canonical(&repo));
            }
            other => panic!("expected BranchCheckedOut, got {other:?}"),
        }
        // `--new-branch` on an existing local branch attaches it, so it collides too.
        match create_worktree(&repo, "feat", &target, true) {
            Err(GitError::BranchCheckedOut { branch, path }) => {
                assert_eq!(branch, "feat");
                assert_eq!(canonical(&path), canonical(&feat));
            }
            other => panic!("expected BranchCheckedOut, got {other:?}"),
        }
        assert!(!target.exists(), "nothing is checked out on refusal");

        let in_use = branch_in_use(&repo, "feat", false).expect("feat is checked out");
        assert_eq!(in_use.branch, "feat");
        assert_eq!(canonical(&in_use.checkout), canonical(&feat));
        assert!(!in_use.main_checkout);
        let main = branch_in_use(&repo, "main", false).expect("main is checked out");
        assert!(main.main_checkout);
        assert_eq!(canonical(&main.checkout), canonical(&repo));
        // A linked checkout whose directory is gone is still no main checkout.
        std::fs::remove_dir_all(&feat).unwrap();
        let gone = branch_in_use(&repo, "feat", false).expect("still registered");
        assert!(!gone.main_checkout);
        assert_eq!(branch_in_use(&repo, "free", false), None);
        assert_eq!(branch_in_use(&repo, "brand-new", true), None);
        create_worktree(&repo, "free", &target, false).expect("a free branch still works");
    }

    #[test]
    fn path_identity_prefers_canonical_filesystem_path() {
        let directory = tempfile::tempdir().expect("create identity directory");
        let dotted = directory.path().join(".");
        assert_eq!(
            path_identity(&dotted),
            directory.path().canonicalize().unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn path_identity_matches_a_directory_symlink_alias() {
        let parent = tempfile::tempdir().expect("create identity parent");
        let actual = parent.path().join("actual");
        let alias = parent.path().join("alias");
        std::fs::create_dir(&actual).expect("create actual directory");
        std::os::unix::fs::symlink(&actual, &alias).expect("create directory alias");

        assert_eq!(path_identity(&actual), path_identity(&alias));
    }

    #[test]
    fn list_linked_worktree_paths_excludes_main_worktree() {
        let (_tmp, repo) = init_temp_repo();
        let wt_tmp = tempfile::tempdir().expect("create worktree tempdir");
        let wt_path = wt_tmp.path().join("wt-feat");
        git_in(
            &repo,
            &["worktree", "add", wt_path.to_str().unwrap(), "-b", "feat"],
        );

        assert_eq!(
            list_linked_worktree_paths(&repo)
                .iter()
                .map(|path| path_identity(path))
                .collect::<Vec<_>>(),
            vec![path_identity(&wt_path)]
        );
    }

    #[test]
    fn fresh_verification_rejects_a_path_replaced_after_cached_discovery() {
        let (_tmp, repo) = init_temp_repo();
        let wt_tmp = tempfile::tempdir().expect("create worktree tempdir");
        let wt_path = wt_tmp.path().join("wt-feat");
        let moved_path = wt_tmp.path().join("moved-feat");
        git_in(
            &repo,
            &["worktree", "add", wt_path.to_str().unwrap(), "-b", "feat"],
        );

        assert!(crate::repository::get_repo_root(&wt_path).is_some());
        assert!(crate::repository::get_repo_common_dir(&wt_path).is_some());
        std::fs::rename(&wt_path, &moved_path).expect("move original checkout");
        std::fs::create_dir(&wt_path).expect("create replacement directory");
        let sentinel = wt_path.join("must-survive.txt");
        std::fs::write(&sentinel, "independent data").expect("write sentinel");

        assert!(verify_linked_worktree_fresh(&repo, &wt_path).is_err());
        assert_eq!(
            std::fs::read_to_string(sentinel).expect("replacement survives"),
            "independent data"
        );
    }

    #[test]
    fn benign_residual_cleanup_accepts_ds_store_and_absence() {
        let parent = tempfile::tempdir().expect("create residual parent");
        let residual = parent.path().join("worktree");
        std::fs::create_dir(&residual).expect("create residual");
        std::fs::write(residual.join(".DS_Store"), "finder metadata").expect("write metadata");

        assert!(remove_benign_residual(&residual).expect("remove benign metadata"));
        assert!(!residual.exists());
        assert!(remove_benign_residual(&residual).expect("already absent is benign"));
    }

    #[test]
    fn benign_residual_cleanup_preserves_foreign_replacement() {
        let parent = tempfile::tempdir().expect("create residual parent");
        let residual = parent.path().join("worktree");
        std::fs::create_dir(&residual).expect("create residual");
        let sentinel = residual.join("must-survive.txt");
        std::fs::write(&sentinel, "foreign data").expect("write sentinel");

        assert!(!remove_benign_residual(&residual).expect("inspect foreign residual"));
        assert_eq!(
            std::fs::read_to_string(sentinel).expect("sentinel survives"),
            "foreign data"
        );
    }

    #[test]
    fn fast_removal_cleans_partial_ds_store_residual_and_preserves_old_path_replacement() {
        let (_tmp, repo) = init_temp_repo();
        let wt_tmp = tempfile::tempdir().expect("create worktree tempdir");
        let wt_path = wt_tmp.path().join("wt-feat");
        git_in(
            &repo,
            &["worktree", "add", wt_path.to_str().unwrap(), "-b", "feat"],
        );
        let verified = verify_linked_worktree_fresh(&repo, &wt_path).expect("verify worktree");
        let replacement_path = wt_path.clone();

        let result = remove_worktree_fast_with(&verified, |quarantine| {
            std::fs::remove_dir_all(quarantine).expect("remove quarantined checkout contents");
            std::fs::create_dir(quarantine).expect("recreate partial quarantine residual");
            std::fs::write(quarantine.join(".DS_Store"), "finder metadata")
                .expect("write partial residual");
            std::fs::create_dir(&replacement_path).expect("recreate old checkout path");
            std::fs::write(replacement_path.join("must-survive.txt"), "foreign data")
                .expect("write replacement sentinel");
            Err(std::io::Error::other(
                "simulated partial remove_dir_all failure",
            ))
        });

        assert!(
            result.is_err(),
            "foreign old-path replacement must stop pruning"
        );
        assert!(
            !wt_tmp
                .path()
                .read_dir()
                .expect("inspect worktree parent")
                .filter_map(Result::ok)
                .any(|entry| entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".okena-removing-")),
            "benign .DS_Store quarantine residual must be removed"
        );
        assert_eq!(
            std::fs::read_to_string(wt_path.join("must-survive.txt"))
                .expect("foreign replacement survives"),
            "foreign data"
        );
    }

    /// A branch a worktree was just created on has never been pushed, so it has
    /// no upstream. Git sets one when the start point is a remote-tracking ref,
    /// and the start point here is `origin/<default>`: the new branch would
    /// claim the default branch as its upstream, and every lookup for "this
    /// branch's pushed commit" would answer with the default branch's tip.
    #[test]
    fn a_new_worktree_branch_claims_no_upstream() {
        let (_tmp, repo, _remote) = repo_with_origin();
        let target_parent = tempfile::tempdir().expect("create target parent");
        let target = target_parent.path().join("wt-feat");

        create_worktree(&repo, "feat/x", &target, true).expect("create worktree");

        assert_eq!(
            git_out(&target, &["symbolic-ref", "--short", "HEAD"]),
            "feat/x"
        );
        assert_eq!(
            git_out(
                &repo,
                &["config", "--default", "", "--get", "branch.feat/x.merge"]
            ),
            "",
            "a branch with nothing pushed must not track the branch it started from"
        );
    }

    /// Same for the pre-resolved start point path, which skips the fetch.
    #[test]
    fn a_worktree_created_from_a_start_point_claims_no_upstream() {
        let (_tmp, repo, _remote) = repo_with_origin();
        let target_parent = tempfile::tempdir().expect("create target parent");
        let target = target_parent.path().join("wt-feat");

        assert_eq!(
            create_worktree_with_start_point(&repo, "feat/y", &target, Some("main"))
                .expect("create worktree"),
            WorktreeBranch::Created
        );

        assert_eq!(
            git_out(&target, &["symbolic-ref", "--short", "HEAD"]),
            "feat/y"
        );
        assert_eq!(
            git_out(
                &repo,
                &["config", "--default", "", "--get", "branch.feat/y.merge"]
            ),
            ""
        );
    }

    #[cfg(unix)]
    #[test]
    fn fast_removal_does_not_follow_directory_symlinks() {
        let (_tmp, repo) = init_temp_repo();
        let wt_tmp = tempfile::tempdir().expect("create worktree tempdir");
        let root = wt_tmp.path().join("wt-feat");
        git_in(
            &repo,
            &["worktree", "add", root.to_str().unwrap(), "-b", "feat"],
        );
        std::fs::create_dir_all(root.join("nested")).expect("create tree");
        std::fs::write(root.join("nested").join("file.txt"), "x").expect("write file");
        let outside = wt_tmp.path().join("outside");
        std::fs::create_dir(&outside).expect("create outside directory");
        std::fs::write(outside.join("keep.txt"), "must survive").expect("write outside file");
        std::os::unix::fs::symlink(&outside, root.join("link")).expect("create symlink");

        let verified = verify_linked_worktree_fresh(&repo, &root).expect("verify worktree");
        remove_worktree_fast(&verified).expect("remove the worktree");

        assert!(!root.exists());
        assert_eq!(
            std::fs::read_to_string(outside.join("keep.txt")).unwrap(),
            "must survive"
        );
    }

    /// A checkout is deleted while the machine keeps running, so a watcher or
    /// an indexer can drop a file into the tree between the walk and the final
    /// `rmdir`. That is a race, not a verdict: the removal used to report the
    /// whole close as failed and put the checkout back.
    #[test]
    fn a_delete_losing_a_race_is_retried() {
        let (_tmp, repo) = init_temp_repo();
        let wt_tmp = tempfile::tempdir().expect("create worktree tempdir");
        let wt_path = wt_tmp.path().join("wt-feat");
        git_in(
            &repo,
            &["worktree", "add", wt_path.to_str().unwrap(), "-b", "feat"],
        );
        let verified = verify_linked_worktree_fresh(&repo, &wt_path).expect("verify worktree");

        let attempts = std::cell::Cell::new(0usize);
        let result = remove_worktree_fast_with(&verified, |quarantine| {
            attempts.set(attempts.get() + 1);
            if attempts.get() == 1 {
                return Err(std::io::Error::from(std::io::ErrorKind::DirectoryNotEmpty));
            }
            std::fs::remove_dir_all(quarantine)
        });

        assert!(result.is_ok(), "{result:?}");
        assert_eq!(attempts.get(), 2, "the second attempt should have run");
        assert!(!wt_path.exists(), "the checkout is gone");
        assert!(
            std::fs::read_dir(wt_tmp.path()).unwrap().next().is_none(),
            "no quarantine is left behind"
        );
    }

    /// A permission failure repeats identically however often it is tried, and
    /// the cause has to survive into the message: that sentence is the whole of
    /// what the user is told when a close fails.
    #[test]
    fn a_permission_failure_is_reported_once_with_its_cause() {
        let (_tmp, repo) = init_temp_repo();
        let wt_tmp = tempfile::tempdir().expect("create worktree tempdir");
        let wt_path = wt_tmp.path().join("wt-feat");
        git_in(
            &repo,
            &["worktree", "add", wt_path.to_str().unwrap(), "-b", "feat"],
        );
        let verified = verify_linked_worktree_fresh(&repo, &wt_path).expect("verify worktree");

        let attempts = std::cell::Cell::new(0usize);
        let result = remove_worktree_fast_with(&verified, |_| {
            attempts.set(attempts.get() + 1);
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        });

        let error = result.expect_err("a permission failure must not be swallowed");
        assert_eq!(attempts.get(), 1, "retrying only delays the same failure");
        assert!(
            error.to_string().contains("permission denied"),
            "the cause must reach the message: {error}"
        );
        assert!(wt_path.exists(), "the checkout is restored, not lost");
    }

    #[test]
    fn removal_preserves_preexisting_quarantines() {
        let (_tmp, repo) = init_temp_repo();
        let wt_tmp = tempfile::tempdir().expect("create worktree tempdir");
        let abandoned = wt_tmp
            .path()
            .join(format!("{QUARANTINE_PREFIX}{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(abandoned.join("src")).expect("create abandoned quarantine");
        std::fs::write(abandoned.join("src").join("main.rs"), "preserved checkout")
            .expect("fill abandoned quarantine");
        let foreign = wt_tmp.path().join(format!("{QUARANTINE_PREFIX}not-a-uuid"));
        std::fs::create_dir(&foreign).expect("create lookalike directory");

        let wt_path = wt_tmp.path().join("wt-feat");
        git_in(
            &repo,
            &["worktree", "add", wt_path.to_str().unwrap(), "-b", "feat"],
        );
        let verified = verify_linked_worktree_fresh(&repo, &wt_path).expect("verify worktree");
        remove_worktree_fast(&verified).expect("remove worktree");

        assert!(!wt_path.exists(), "the requested checkout is removed");
        assert_eq!(
            std::fs::read_to_string(abandoned.join("src/main.rs")).unwrap(),
            "preserved checkout"
        );
        assert!(
            foreign.exists(),
            "a name this module never wrote is not ours"
        );
    }

    #[test]
    fn guarded_fast_removal_rejects_a_replaced_checkout() {
        let (_tmp, repo) = init_temp_repo();
        let wt_tmp = tempfile::tempdir().expect("create worktree tempdir");
        let wt_path = wt_tmp.path().join("wt-feat");
        let moved_path = wt_tmp.path().join("moved-feat");
        git_in(
            &repo,
            &["worktree", "add", wt_path.to_str().unwrap(), "-b", "feat"],
        );
        let verified = verify_linked_worktree_fresh(&repo, &wt_path).unwrap();
        std::fs::rename(&wt_path, &moved_path).expect("move original checkout");
        std::fs::create_dir(&wt_path).expect("create replacement directory");
        let sentinel = wt_path.join("must-survive.txt");
        std::fs::write(&sentinel, "independent data").expect("write sentinel");

        assert!(remove_worktree_fast(&verified).is_err());
        assert!(moved_path.exists());
        assert_eq!(
            std::fs::read_to_string(sentinel).expect("replacement survives"),
            "independent data"
        );
    }

    /// Orphan a worktree the way `git worktree prune` does: drop the main
    /// repo's metadata entry and leave the checkout on disk with a dangling
    /// `.git` pointer.
    fn orphaned_worktree_fixture() -> (tempfile::TempDir, PathBuf, tempfile::TempDir, PathBuf) {
        let (tmp, repo) = init_temp_repo();
        let wt_tmp = tempfile::tempdir().expect("create worktree tempdir");
        let wt_path = wt_tmp.path().join("wt-feat");
        git_in(
            &repo,
            &["worktree", "add", wt_path.to_str().unwrap(), "-b", "feat"],
        );
        std::fs::remove_dir_all(repo.join(".git").join("worktrees").join("wt-feat"))
            .expect("prune the worktree metadata entry");
        (tmp, repo, wt_tmp, wt_path)
    }

    #[test]
    fn orphaned_worktree_is_removable_when_git_refuses() {
        let (_tmp, repo, _wt_tmp, wt_path) = orphaned_worktree_fixture();

        // The status-128 failure users hit: neither git nor the verified path
        // can touch a checkout the repo no longer registers.
        assert!(verify_linked_worktree_fresh(&repo, &wt_path).is_err());

        let orphaned = verify_orphaned_worktree(&repo, &wt_path).expect("verify orphaned checkout");
        assert_eq!(orphaned.checkout_path(), wt_path);
        remove_orphaned_worktree(&orphaned).expect("remove orphaned checkout");
        assert!(!wt_path.exists());
    }

    #[test]
    fn orphan_verification_rejects_a_healthy_worktree() {
        let (_tmp, repo) = init_temp_repo();
        let wt_tmp = tempfile::tempdir().expect("create worktree tempdir");
        let wt_path = wt_tmp.path().join("wt-feat");
        git_in(
            &repo,
            &["worktree", "add", wt_path.to_str().unwrap(), "-b", "feat"],
        );

        assert!(verify_orphaned_worktree(&repo, &wt_path).is_err());
        assert!(wt_path.exists());
    }

    #[test]
    fn orphan_verification_rejects_a_standalone_repository() {
        let (_tmp, repo) = init_temp_repo();
        let (_other_tmp, other_repo) = init_temp_repo();

        // A repo with its own `.git` directory is never a pruned worktree of
        // ours, whichever path the caller hands us.
        assert!(verify_orphaned_worktree(&repo, &other_repo).is_err());
        assert!(other_repo.join(".git").exists());
    }

    #[test]
    fn orphan_verification_rejects_a_foreign_parent() {
        let (_tmp, _repo, _wt_tmp, wt_path) = orphaned_worktree_fixture();
        let (_other_tmp, other_repo) = init_temp_repo();

        // The pointer names a `worktrees/` entry, but under a different repo —
        // this is the check that stops one project deleting another's checkout.
        assert!(verify_orphaned_worktree(&other_repo, &wt_path).is_err());
        assert!(wt_path.exists());
    }

    #[test]
    fn orphan_removal_rejects_a_checkout_replaced_after_verification() {
        let (_tmp, repo, wt_tmp, wt_path) = orphaned_worktree_fixture();
        let orphaned = verify_orphaned_worktree(&repo, &wt_path).expect("verify orphaned checkout");

        let moved_path = wt_tmp.path().join("moved-feat");
        std::fs::rename(&wt_path, &moved_path).expect("move original checkout");
        std::fs::create_dir(&wt_path).expect("create replacement directory");
        let sentinel = wt_path.join("must-survive.txt");
        std::fs::write(&sentinel, "independent data").expect("write sentinel");

        assert!(remove_orphaned_worktree(&orphaned).is_err());
        assert!(moved_path.exists());
        assert_eq!(
            std::fs::read_to_string(sentinel).expect("replacement survives"),
            "independent data"
        );
    }

    #[test]
    fn worktree_move_returns_fresh_ownership() {
        let (_tmp, repo) = init_temp_repo();
        let wt_tmp = tempfile::tempdir().expect("create worktree tempdir");
        let old_path = wt_tmp.path().join("wt-feat");
        let new_path = wt_tmp.path().join("renamed-feat");
        git_in(
            &repo,
            &["worktree", "add", old_path.to_str().unwrap(), "-b", "feat"],
        );
        let verified = verify_linked_worktree_fresh(&repo, &old_path).unwrap();

        let moved = move_worktree(&verified, &new_path).expect("move linked worktree");

        assert_eq!(moved.checkout_path(), new_path);
        assert!(!old_path.exists());
        assert!(verify_linked_worktree_fresh(&repo, &new_path).is_ok());
    }

    #[test]
    fn get_worktree_branches_returns_branch_names() {
        let (_tmp, repo) = init_temp_repo();
        let wt_tmp = tempfile::tempdir().expect("create worktree tempdir");
        let wt_path = wt_tmp.path().join("wt-feat");
        git_in(
            &repo,
            &["worktree", "add", wt_path.to_str().unwrap(), "-b", "feat"],
        );

        let mut branches = crate::repository::get_worktree_branches(&repo);
        branches.sort();
        assert_eq!(branches, vec!["feat", "main"]);
    }

    #[test]
    fn create_refuses_existing_unregistered_directory_without_deleting_it() {
        let (_tmp, repo) = init_temp_repo();
        let target_parent = tempfile::tempdir().expect("create target parent");
        let target = target_parent.path().join("existing-directory");
        std::fs::create_dir(&target).expect("create existing target");
        let sentinel = target.join("keep-me.txt");
        std::fs::write(&sentinel, "user data").expect("write sentinel");

        let result = create_worktree(&repo, "feature", &target, true);

        assert!(matches!(
            result,
            Err(GitError::WorktreeExists { ref path }) if path == &target
        ));
        assert_eq!(
            std::fs::read_to_string(sentinel).expect("existing data survives"),
            "user data"
        );
    }

    /// Read-only git, returning trimmed stdout.
    fn git_out(repo: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .expect("git command failed");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn commit_in(repo: &Path, name: &str) {
        std::fs::write(repo.join(name), name).expect("write file");
        git_in(repo, &["add", "."]);
        git_in(repo, &["-c", "commit.gpgsign=false", "commit", "-m", name]);
    }

    /// Push `feature` and drop the local copy, leaving only `origin/feature` —
    /// the shape a remote-only entry in the branch picker has.
    fn push_and_forget_feature(repo: &Path) {
        git_in(repo, &["branch", "feature"]);
        git_in(repo, &["push", "-q", "origin", "feature"]);
        git_in(repo, &["branch", "-D", "feature"]);
        git_in(repo, &["fetch", "-q", "origin"]);
    }

    /// A repository with no remote has no `origin/<default>` at all, so a start
    /// point built from that name is a fatal invalid reference.
    #[test]
    fn a_local_only_repository_starts_a_new_branch_from_its_local_default() {
        let (_tmp, repo) = init_temp_repo();
        // Take HEAD off the default branch, so starting from HEAD instead of
        // the resolved default would be visible.
        git_in(&repo, &["checkout", "-q", "-b", "side"]);
        commit_in(&repo, "side.txt");

        let target_parent = tempfile::tempdir().expect("create target parent");
        let target = target_parent.path().join("wt-feature");

        create_worktree(&repo, "feature", &target, true).expect("create from a local default");

        assert_eq!(
            git_out(&target, &["symbolic-ref", "--short", "HEAD"]),
            "feature"
        );
        assert_eq!(
            git_out(&target, &["rev-parse", "HEAD"]),
            git_out(&repo, &["rev-parse", "main"]),
            "the new branch starts from the local default branch"
        );
    }

    /// Same fallback for the pre-fetched entry point the daemon uses.
    #[test]
    fn a_pre_resolved_start_point_falls_back_to_the_local_branch() {
        let (_tmp, repo) = init_temp_repo();
        git_in(&repo, &["checkout", "-q", "-b", "side"]);
        commit_in(&repo, "side.txt");

        let target_parent = tempfile::tempdir().expect("create target parent");
        let target = target_parent.path().join("wt-feature");

        create_worktree_with_start_point(&repo, "feature", &target, Some("main"))
            .expect("create from a local start point");

        assert_eq!(
            git_out(&target, &["symbolic-ref", "--short", "HEAD"]),
            "feature"
        );
        assert_eq!(
            git_out(&target, &["rev-parse", "HEAD"]),
            git_out(&repo, &["rev-parse", "main"])
        );
    }

    /// `--new-branch` on a branch that already exists checks it out where it
    /// is instead of failing on `-b`, through both entry points.
    #[test]
    fn creating_an_existing_local_branch_checks_it_out() {
        let (_tmp, repo, _remote) = repo_with_origin();
        git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        commit_in(&repo, "feature.txt");
        git_in(&repo, &["checkout", "-q", "main"]);
        let feature_tip = git_out(&repo, &["rev-parse", "feature"]);
        let target_parent = tempfile::tempdir().expect("create target parent");

        let daemon_target = target_parent.path().join("wt-daemon");
        assert_eq!(
            create_worktree_with_start_point(&repo, "feature", &daemon_target, Some("main"))
                .expect("attach the existing branch"),
            WorktreeBranch::Existing
        );
        assert_eq!(
            git_out(&daemon_target, &["symbolic-ref", "--short", "HEAD"]),
            "feature"
        );
        assert_eq!(git_out(&daemon_target, &["rev-parse", "HEAD"]), feature_tip);
        git_in(
            &repo,
            &[
                "worktree",
                "remove",
                daemon_target.to_str().expect("utf-8 path"),
            ],
        );

        let workspace_target = target_parent.path().join("wt-workspace");
        create_worktree(&repo, "feature", &workspace_target, true)
            .expect("attach the existing branch");
        assert_eq!(
            git_out(&workspace_target, &["symbolic-ref", "--short", "HEAD"]),
            "feature"
        );
        assert_eq!(
            git_out(&workspace_target, &["rev-parse", "HEAD"]),
            feature_tip
        );
    }

    /// `--new-branch` on a branch that exists only as `origin/feature` makes a
    /// local branch tracking it at the remote tip, through both entry points.
    #[test]
    fn creating_a_remote_only_branch_tracks_it() {
        let (_tmp, repo, _remote) = repo_with_origin();
        git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        commit_in(&repo, "feature.txt");
        git_in(&repo, &["checkout", "-q", "main"]);
        git_in(&repo, &["push", "-q", "origin", "feature"]);
        git_in(&repo, &["branch", "-D", "feature"]);
        let remote_tip = git_out(&repo, &["rev-parse", "origin/feature"]);
        assert_ne!(remote_tip, git_out(&repo, &["rev-parse", "main"]));
        let target_parent = tempfile::tempdir().expect("create target parent");
        let assert_tracks = |target: &Path| {
            assert_eq!(
                git_out(target, &["symbolic-ref", "--short", "HEAD"]),
                "feature"
            );
            assert_eq!(git_out(target, &["rev-parse", "HEAD"]), remote_tip);
            assert_eq!(
                git_out(target, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
                "origin/feature"
            );
        };

        let daemon_target = target_parent.path().join("wt-daemon");
        assert_eq!(
            create_worktree_with_start_point(&repo, "feature", &daemon_target, Some("main"))
                .expect("track the remote branch"),
            WorktreeBranch::TrackingRemote
        );
        assert_tracks(&daemon_target);
        git_in(
            &repo,
            &[
                "worktree",
                "remove",
                daemon_target.to_str().expect("utf-8 path"),
            ],
        );
        git_in(&repo, &["branch", "-D", "feature"]);

        let workspace_target = target_parent.path().join("wt-workspace");
        create_worktree(&repo, "feature", &workspace_target, true)
            .expect("track the remote branch");
        assert_tracks(&workspace_target);
    }

    /// With both a local `feature` and `origin/feature`, `--new-branch` takes
    /// the local branch as it is and adds no upstream.
    #[test]
    fn creating_a_branch_that_is_local_and_on_origin_keeps_the_local_one() {
        let (_tmp, repo, _remote) = repo_with_origin();
        git_in(&repo, &["checkout", "-q", "-b", "feature"]);
        commit_in(&repo, "remote.txt");
        git_in(&repo, &["push", "-q", "origin", "feature"]);
        git_in(&repo, &["reset", "-q", "--hard", "main"]);
        commit_in(&repo, "local.txt");
        git_in(&repo, &["checkout", "-q", "main"]);
        let local_tip = git_out(&repo, &["rev-parse", "feature"]);
        assert_ne!(local_tip, git_out(&repo, &["rev-parse", "origin/feature"]));
        let target_parent = tempfile::tempdir().expect("create target parent");

        let target = target_parent.path().join("wt-feature");
        assert_eq!(
            create_worktree_with_start_point(&repo, "feature", &target, Some("main"))
                .expect("attach the local branch"),
            WorktreeBranch::Existing
        );
        assert_eq!(git_out(&target, &["rev-parse", "HEAD"]), local_tip);
        let upstream = std::process::Command::new("git")
            .args(["rev-parse", "--abbrev-ref", "feature@{upstream}"])
            .current_dir(&repo)
            .output()
            .expect("run git");
        assert!(!upstream.status.success(), "no upstream may be added");
    }

    /// Handing `origin/feature` to `git worktree add` detaches HEAD; the pick
    /// has to become a local branch tracking it.
    #[test]
    fn a_remote_only_branch_becomes_an_attached_local_tracking_branch() {
        let (_tmp, repo, _remote) = repo_with_origin();
        push_and_forget_feature(&repo);

        let target_parent = tempfile::tempdir().expect("create target parent");
        let target = target_parent.path().join("wt-feature");

        create_worktree(&repo, "origin/feature", &target, false)
            .expect("create from a remote-only branch");

        assert_eq!(
            git_out(&target, &["symbolic-ref", "--short", "HEAD"]),
            "feature",
            "the checkout must be attached to a local branch, not detached"
        );
        assert_eq!(
            git_out(&target, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
            "origin/feature"
        );
    }

    /// Collision policy: a local branch of the derived name already exists, so
    /// the checkout attaches to it rather than inventing a second name or
    /// moving the branch onto the remote tip.
    #[test]
    fn a_remote_pick_whose_local_name_exists_checks_out_that_local_branch() {
        let (_tmp, repo, _remote) = repo_with_origin();
        push_and_forget_feature(&repo);
        commit_in(&repo, "later.txt");
        git_in(&repo, &["branch", "-f", "feature", "main"]);

        let target_parent = tempfile::tempdir().expect("create target parent");
        let target = target_parent.path().join("wt-feature");

        create_worktree(&repo, "origin/feature", &target, false)
            .expect("create from a colliding remote pick");

        assert_eq!(
            git_out(&target, &["symbolic-ref", "--short", "HEAD"]),
            "feature"
        );
        assert_eq!(
            git_out(&target, &["rev-parse", "HEAD"]),
            git_out(&repo, &["rev-parse", "feature"]),
            "the existing local branch wins over the remote tip"
        );
        assert_ne!(
            git_out(&target, &["rev-parse", "HEAD"]),
            git_out(&repo, &["rev-parse", "origin/feature"])
        );
    }
}
