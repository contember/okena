//! Periodic sweep of orphaned processes whose working directory was deleted.
//!
//! Removing a worktree stops what still runs inside it
//! (`WorktreeRemovalPlan::kill_leftover_processes`), but a checkout deleted
//! outside Okena (`rm -rf`, `git worktree remove` in a shell), or a process
//! that escaped that kill, keeps running with a deleted cwd: dev servers,
//! Storybooks and watchers that hold gigabytes for nothing.
//!
//! A process is killed only when all of these hold (pure rules in
//! `okena_terminal::process_sweep::select_orphans`):
//! - it is not protected (Okena, the agents, Docker, multiplexers, editors,
//!   browsers, plus `process_sweep.protected_names`, see `ProtectedNames`),
//!   not attached to a live terminal, not an `.app` outside the roots;
//! - its cwd was deleted: a cwd that still exists never qualifies;
//! - that cwd lay under a development root: every tracked project, the
//!   directory holding each worktree checkout, and every checkout (plus its
//!   parent) removed during this daemon's life;
//! - it is an orphan: its parent is init/launchd, the user's service
//!   manager, the daemon, or a process that qualifies itself;
//! - it is at least 60 s old.
//!
//! Nothing is taken because its parent or group was. Settings:
//! `process_sweep.enabled` / `process_sweep.interval_secs` /
//! `process_sweep.protected_names`, read every pass.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use okena_hooks::HookMonitor;
use okena_state::Toast;
use okena_terminal::process_sweep::{
    self, KillOptions, KilledProcess, ORPHAN_MIN_AGE, ProcessEntry, ProtectedNames,
};
use okena_workspace::persistence::{AppSettings, worktree_checkout_path};
use okena_workspace::state::Workspace;
use parking_lot::Mutex;

/// How often the loop re-reads the settings while waiting for the next pass,
/// so a shortened interval or a re-enabled sweep applies within this delay.
const SETTINGS_POLL: Duration = Duration::from_secs(30);

/// Result of one pass, also the reply to `ActionRequest::SweepProcesses`.
#[derive(Clone, Debug, Default)]
pub struct SweepReport {
    pub dry_run: bool,
    pub dev_roots: Vec<PathBuf>,
    /// Processes the rules select (all of them, also in a killing pass).
    pub candidates: Vec<ProcessEntry>,
    /// What happened to each candidate; empty in a dry run.
    pub killed: Vec<KilledProcess>,
}

impl SweepReport {
    /// The action reply: `{dry_run, dev_roots, candidates, killed}`.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "dry_run": self.dry_run,
            "dev_roots": self.dev_roots,
            "candidates": self.candidates,
            "killed": self.killed,
        })
    }

    fn stopped(&self) -> impl Iterator<Item = &KilledProcess> {
        self.killed.iter().filter(|k| k.was_stopped())
    }
}

pub async fn run_process_sweep(
    workspace: Arc<Mutex<Workspace>>,
    settings: Arc<Mutex<AppSettings>>,
    hook_monitor: Option<HookMonitor>,
) {
    if !process_sweep::SUPPORTED {
        return;
    }
    let mut last_pass = Instant::now();
    loop {
        tokio::time::sleep(SETTINGS_POLL).await;
        let config = settings.lock().process_sweep.clone();
        if !config.enabled {
            continue;
        }
        if last_pass.elapsed() < Duration::from_secs(u64::from(config.interval_secs)) {
            continue;
        }
        last_pass = Instant::now();
        let protected = config.protection();
        if let Err(error) = sweep(&workspace, hook_monitor.as_ref(), protected, false).await {
            log::warn!("[process-sweep] pass failed: {error}");
        }
    }
}

/// Run one pass now, sparing what `protected` names. `dry_run` only lists the
/// candidates.
pub async fn sweep(
    workspace: &Arc<Mutex<Workspace>>,
    hook_monitor: Option<&HookMonitor>,
    protected: ProtectedNames,
    dry_run: bool,
) -> Result<SweepReport, String> {
    let tracked = tracked_paths(&workspace.lock());
    let roots = dev_roots(
        &tracked,
        &process_sweep::removed_roots(),
        process_sweep::home_dir().as_deref(),
    );
    let report = tokio::task::spawn_blocking(move || sweep_blocking(roots, &protected, dry_run))
        .await
        .map_err(|error| format!("process sweep task failed: {error}"))??;

    let stopped: Vec<&KilledProcess> = report.stopped().collect();
    if !stopped.is_empty()
        && let Some(monitor) = hook_monitor
    {
        monitor.push_toast(Toast::info(toast_message(&stopped)));
    }
    Ok(report)
}

/// Snapshot, select and (unless `dry_run`) kill, on a blocking thread.
fn sweep_blocking(
    raw_roots: Vec<PathBuf>,
    protected: &ProtectedNames,
    dry_run: bool,
) -> Result<SweepReport, String> {
    let home = process_sweep::home_dir();
    let canonical_home = home.as_deref().and_then(|h| std::fs::canonicalize(h).ok());
    let too_broad = |alias: &Path| {
        process_sweep::is_too_broad_root(alias, home.as_deref())
            || process_sweep::is_too_broad_root(alias, canonical_home.as_deref())
    };
    let mut seen = HashSet::new();
    // Checked again after resolving: a project symlinked to `/` or the home
    // directory passes the check on its spelled path.
    let dev_roots: Vec<PathBuf> = raw_roots
        .iter()
        .map(|root| process_sweep::resolve_root_aliases(root))
        .filter(|aliases| !aliases.iter().any(|alias| too_broad(alias)))
        .flatten()
        .filter(|root| seen.insert(root.clone()))
        .collect();
    let snapshot = process_sweep::snapshot()?;
    let candidates = process_sweep::select_orphans(
        &snapshot,
        &dev_roots,
        process_sweep::now_epoch_secs(),
        ORPHAN_MIN_AGE,
        protected,
    );
    let killed = if dry_run || candidates.is_empty() {
        Vec::new()
    } else {
        process_sweep::kill_processes(&candidates, KillOptions::default())
    };
    for process in &killed {
        let cwd = process
            .cwd
            .as_deref()
            .map(|cwd| cwd.display().to_string())
            .unwrap_or_default();
        if process.was_stopped() {
            log::info!(
                "[process-sweep] stopped orphan pid {} ({}, {:?}) in deleted {cwd}: {}",
                process.pid,
                process.name,
                process.outcome,
                process.args
            );
        } else if process.outcome == process_sweep::KillOutcome::Survived {
            log::warn!(
                "[process-sweep] orphan pid {} ({}) in deleted {cwd} survived SIGKILL",
                process.pid,
                process.name
            );
        }
    }
    Ok(SweepReport {
        dry_run,
        dev_roots,
        candidates,
        killed,
    })
}

/// The paths a workspace tracks, split by what they contribute to the roots.
#[derive(Debug, Default)]
struct TrackedPaths {
    /// Every project's own directory (a worktree project's may be a
    /// subdirectory of its checkout).
    projects: Vec<PathBuf>,
    /// Every worktree checkout.
    checkouts: Vec<PathBuf>,
}

fn tracked_paths(workspace: &Workspace) -> TrackedPaths {
    let mut paths = TrackedPaths::default();
    for project in &workspace.data().projects {
        paths.projects.push(PathBuf::from(&project.path));
        if project.worktree_info.is_some() {
            paths
                .checkouts
                .push(worktree_checkout_path(project).to_path_buf());
        }
    }
    paths
}

/// Development roots: every tracked project directory, the directory holding
/// each worktree checkout (where sibling checkouts come and go), and every
/// removed checkout with its parent. Not the parent of a plain project: that
/// is usually the whole `~/code`, full of directories Okena knows nothing
/// about. Roots too broad to sweep (`/`, `$HOME` and its ancestors) are
/// dropped, as are relative paths.
fn dev_roots(tracked: &TrackedPaths, removed: &[PathBuf], home: Option<&Path>) -> Vec<PathBuf> {
    // A custom template such as `../{repo}-{branch}` puts checkouts next to
    // their plain project, so their container would be that project's parent.
    let plain_parents: HashSet<&Path> = tracked
        .projects
        .iter()
        .filter(|project| {
            !tracked
                .checkouts
                .iter()
                .any(|checkout| project.starts_with(checkout))
        })
        .filter_map(|project| project.parent())
        .collect();
    let not_plain_parent = |path: &&Path| !plain_parents.contains(path);
    let projects = tracked.projects.iter().map(PathBuf::as_path);
    let containers = tracked
        .checkouts
        .iter()
        .filter_map(|path| path.parent())
        .filter(not_plain_parent);
    let removed = removed.iter().flat_map(|path| {
        std::iter::once(path.as_path()).chain(path.parent().filter(not_plain_parent))
    });
    let mut seen = HashSet::new();
    projects
        .chain(containers)
        .chain(removed)
        .filter(|root| root.is_absolute())
        .filter(|root| !process_sweep::is_too_broad_root(root, home))
        .map(Path::to_path_buf)
        .filter(|root| seen.insert(root.clone()))
        .collect()
}

fn toast_message(stopped: &[&KilledProcess]) -> String {
    let mut names: Vec<&str> = stopped.iter().map(|p| p.name.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    let shown = names.iter().take(4).copied().collect::<Vec<_>>().join(", ");
    let more = if names.len() > 4 { ", …" } else { "" };
    let count = stopped.len();
    let noun = if count == 1 { "process" } else { "processes" };
    format!("Stopped {count} orphaned {noun} in deleted directories ({shown}{more})")
}

/// Run `ActionRequest::SweepProcesses` and render the reply.
pub async fn sweep_action(
    workspace: &Arc<Mutex<Workspace>>,
    hook_monitor: Option<&HookMonitor>,
    protected: ProtectedNames,
    dry_run: bool,
) -> okena_core::api::CommandResult {
    use okena_core::api::CommandResult;
    match sweep(workspace, hook_monitor, protected, dry_run).await {
        Ok(report) => CommandResult::Ok(Some(report.to_json())),
        Err(error) => CommandResult::Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `/…` on this platform: Windows needs a drive to call a path absolute.
    fn path(path: &str) -> PathBuf {
        if cfg!(windows) && path.starts_with('/') {
            PathBuf::from(format!("C:{path}"))
        } else {
            PathBuf::from(path)
        }
    }

    fn paths(list: &[&str]) -> Vec<PathBuf> {
        list.iter().copied().map(path).collect()
    }

    #[test]
    fn dev_roots_are_projects_worktree_containers_and_removed_checkouts() {
        let roots = dev_roots(
            &TrackedPaths {
                projects: paths(&[
                    "/Users/u/code/app",
                    "/Users/u/code/app-wt/feature",
                    "/Users/u/code/app-wt/mono/packages/web",
                ]),
                checkouts: paths(&["/Users/u/code/app-wt/feature", "/Users/u/code/app-wt/mono"]),
            },
            &paths(&["/Users/u/old/app-wt/gone"]),
            Some(&path("/Users/u")),
        );
        assert_eq!(
            roots,
            paths(&[
                "/Users/u/code/app",
                "/Users/u/code/app-wt/feature",
                "/Users/u/code/app-wt/mono/packages/web",
                "/Users/u/code/app-wt",
                "/Users/u/old/app-wt/gone",
                "/Users/u/old/app-wt",
            ])
        );
        assert!(
            !roots.contains(&path("/Users/u/code")),
            "a plain project's parent is not a root"
        );
    }

    #[test]
    fn a_sibling_worktree_template_does_not_make_the_projects_parent_a_root() {
        let roots = dev_roots(
            &TrackedPaths {
                projects: paths(&["/Users/u/code/app", "/Users/u/code/app-feature"]),
                checkouts: paths(&["/Users/u/code/app-feature"]),
            },
            &paths(&["/Users/u/code/app-gone"]),
            Some(&path("/Users/u")),
        );
        assert_eq!(
            roots,
            paths(&[
                "/Users/u/code/app",
                "/Users/u/code/app-feature",
                "/Users/u/code/app-gone",
            ])
        );
    }

    #[test]
    fn dev_roots_drop_home_root_and_relative_paths() {
        let roots = dev_roots(
            &TrackedPaths {
                projects: paths(&["/Users/u", "/", "relative/x"]),
                checkouts: paths(&["/Users/u/wt", "/top"]),
            },
            &paths(&["/Users/u"]),
            Some(&path("/Users/u")),
        );
        assert!(roots.is_empty(), "{roots:?}");
    }

    fn killed(name: &str) -> KilledProcess {
        KilledProcess {
            pid: 1234,
            name: name.to_string(),
            args: name.to_string(),
            cwd: None,
            outcome: process_sweep::KillOutcome::Terminated,
        }
    }

    #[test]
    fn toast_names_distinct_processes() {
        let list = [killed("node"), killed("node"), killed("workerd")];
        let refs: Vec<&KilledProcess> = list.iter().collect();
        assert_eq!(
            toast_message(&refs),
            "Stopped 3 orphaned processes in deleted directories (node, workerd)"
        );
    }

    // `process_sweep::snapshot` reads the process table only on these two.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dry_run_lists_without_killing() {
        let workspace = Arc::new(Mutex::new(Workspace::new(
            crate::test_support::empty_workspace_data(),
        )));
        let report = sweep(&workspace, None, ProtectedNames::default(), true)
            .await
            .unwrap();
        assert!(report.dry_run);
        assert!(report.killed.is_empty());
    }
}
