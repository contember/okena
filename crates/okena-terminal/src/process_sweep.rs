//! Find and stop processes left behind in a directory tree.
//!
//! Okena's terminal teardown kills what runs in its own panes, but a process
//! that detached itself (`( cd dir; cmd ) & disown`, a daemonizing dev server)
//! reparents to launchd/init and drops out of every tree Okena walks. This
//! module finds such processes by what they still have in common with the
//! checkout: their current working directory.
//!
//! Layers:
//! - [`snapshot`] reads the process table (current uid only): pid, ppid, pgid,
//!   start marker, name, exe, argv, cwd, and whether that cwd was deleted.
//! - The selection functions ([`select_under_roots`], [`select_orphans`]) are
//!   pure over a [`ProcessSnapshot`], so the rules are unit-tested with
//!   synthetic tables.
//! - [`kill_processes`] sends `SIGTERM`, waits, then `SIGKILL`s survivors,
//!   revalidating each pid against its start marker before every signal.
//!
//! Protection ([`protected_pids`]): pid ≤ 1, this process and its ancestors,
//! other users' processes (never in a snapshot), anything [`ProtectedNames`]
//! matches ([`BUILTIN_PROTECTED_NAMES`] plus the user's
//! `process_sweep.protected_names`), and the ancestors of an agent or `okena`
//! process (the shell that ran `okena worktree rm` from inside the checkout).

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use parking_lot::Mutex;
use serde::Serialize;

/// Programs no sweep or removal ever signals, matched by [`ProtectedNames`].
///
/// - `okena`: Okena itself (`okena`, `okena-daemon`, `Okena.app`, …).
/// - `claude`, `codex`: the AI coding agents Okena integrates with. An agent
///   working in a checkout is the user's session, not a leftover.
/// - `docker`, `dockerd`, `com.docker` (Docker Desktop's `com.docker.*`
///   helpers, everything in `Docker.app`): containers are stopped through
///   Compose, never by signalling the CLI or the VM.
pub const BUILTIN_PROTECTED_NAMES: &[&str] = &[
    "okena",
    "claude",
    "codex",
    "docker",
    "dockerd",
    "com.docker",
];

/// Protected programs whose ancestors are protected too: a shell that runs
/// `okena worktree rm` (or an agent) from inside the checkout being removed
/// must survive the removal it asked for.
const DRIVER_PROCESS_NAMES: &[&str] = &["okena", "claude", "codex"];

/// The program names a sweep or removal must not signal:
/// [`BUILTIN_PROTECTED_NAMES`] plus the user's extra names
/// (`process_sweep.protected_names`).
///
/// A name matches a process when one of its identity tokens (the process
/// name, its executable's file name, an `.app` bundle on its executable path,
/// the file name of `argv[0]`, and of `argv[1]` unless it is a flag: the
/// script an interpreter runs) equals the name or starts with it followed by a
/// character that is not a letter or digit, ignoring case. So `okena` matches
/// `okena`, `okena-daemon` and `Okena.app`, `docker` matches
/// `Docker Desktop`, but `vault` does not match `vaultwarden`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProtectedNames {
    /// Lowercased, trimmed, non-empty.
    extra: Vec<String>,
}

impl ProtectedNames {
    /// The built-in names plus `extra` (trimmed, case ignored, blanks dropped).
    pub fn with_extra<I, S>(extra: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut names: Vec<String> = Vec::new();
        for name in extra {
            let name = name.as_ref().trim().to_lowercase();
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        }
        Self { extra: names }
    }

    /// Whether the process itself is protected by name.
    pub fn protects(&self, process: &ProcessEntry) -> bool {
        let names = BUILTIN_PROTECTED_NAMES
            .iter()
            .copied()
            .chain(self.extra.iter().map(String::as_str));
        matches_any(process, names)
    }
}

/// One process of the current user.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ProcessEntry {
    pub pid: i32,
    pub ppid: i32,
    pub pgid: i32,
    /// Platform birth marker (see `session_backend`), `None` when unreadable.
    /// A process without one is never signalled.
    #[serde(skip)]
    pub start_marker: Option<u128>,
    /// Start time, seconds since the Unix epoch.
    pub started_at: Option<u64>,
    pub name: String,
    pub exe: Option<PathBuf>,
    pub argv: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// The cwd directory was removed (the path is gone, or names another
    /// directory now).
    pub cwd_deleted: bool,
}

impl ProcessEntry {
    /// `argv` joined by spaces and cut to a log-friendly length.
    pub fn short_args(&self) -> String {
        const MAX: usize = 160;
        let joined = if self.argv.is_empty() {
            self.name.clone()
        } else {
            self.argv.join(" ")
        };
        if joined.chars().count() <= MAX {
            joined
        } else {
            let cut: String = joined.chars().take(MAX).collect();
            format!("{cut}…")
        }
    }
}

/// The current user's processes plus the identity of the process that took it.
#[derive(Clone, Debug, Default)]
pub struct ProcessSnapshot {
    pub own_pid: i32,
    pub own_pgid: i32,
    pub processes: Vec<ProcessEntry>,
}

impl ProcessSnapshot {
    fn by_pid(&self) -> HashMap<i32, &ProcessEntry> {
        self.processes.iter().map(|p| (p.pid, p)).collect()
    }

    fn children(&self) -> HashMap<i32, Vec<i32>> {
        let mut children: HashMap<i32, Vec<i32>> = HashMap::new();
        for process in &self.processes {
            children.entry(process.ppid).or_default().push(process.pid);
        }
        children
    }

    fn entries(&self, pids: &[i32]) -> Vec<ProcessEntry> {
        let by_pid = self.by_pid();
        pids.iter()
            .filter_map(|pid| by_pid.get(pid).map(|p| (*p).clone()))
            .collect()
    }
}

// ── Protection ───────────────────────────────────────────────────────────

/// The identifying strings of a process, lowercased: name, exe file name, any
/// `.app` bundle on the exe path, and the file names of `argv[0]` and of
/// `argv[1]` unless it is a flag.
fn identity_tokens(process: &ProcessEntry) -> Vec<String> {
    fn file_name(s: &str) -> Option<String> {
        Path::new(s)
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
    }
    let mut tokens = vec![process.name.to_lowercase()];
    if let Some(exe) = &process.exe {
        if let Some(name) = exe.file_name() {
            tokens.push(name.to_string_lossy().to_lowercase());
        }
        for component in exe.components() {
            let part = component.as_os_str().to_string_lossy();
            if part.to_lowercase().ends_with(".app") {
                tokens.push(part.to_lowercase());
            }
        }
    }
    if let Some(arg0) = process.argv.first().and_then(|a| file_name(a)) {
        tokens.push(arg0);
    }
    if let Some(arg1) = process.argv.get(1).filter(|a| !a.starts_with('-'))
        && let Some(name) = file_name(arg1)
    {
        tokens.push(name);
    }
    tokens
}

/// Whether `token` is `name` or starts with it followed by a character that is
/// not a letter or digit (both lowercase).
fn token_matches(token: &str, name: &str) -> bool {
    token
        .strip_prefix(name)
        .is_some_and(|rest| rest.chars().next().is_none_or(|c| !c.is_alphanumeric()))
}

fn matches_any<'a>(process: &ProcessEntry, names: impl IntoIterator<Item = &'a str>) -> bool {
    let tokens = identity_tokens(process);
    names
        .into_iter()
        .any(|name| tokens.iter().any(|token| token_matches(token, name)))
}

/// Every pid of `snapshot` that must never be signalled: pid ≤ 1, the
/// snapshot's own pid and its ancestors, processes `names` protects, and the
/// ancestors of a protected agent or `okena` process.
pub fn protected_pids(snapshot: &ProcessSnapshot, names: &ProtectedNames) -> HashSet<i32> {
    let by_pid = snapshot.by_pid();
    let mut protected: HashSet<i32> = HashSet::new();
    let protect_with_ancestors = |start: i32, protected: &mut HashSet<i32>| {
        let mut pid = start;
        // Bounded walk: a corrupt table with a ppid cycle must not hang.
        for _ in 0..4096 {
            if !protected.insert(pid) && pid != start {
                break;
            }
            match by_pid.get(&pid) {
                Some(process) if process.ppid > 0 && process.ppid != pid => pid = process.ppid,
                _ => break,
            }
        }
    };
    protect_with_ancestors(snapshot.own_pid, &mut protected);
    for process in &snapshot.processes {
        if process.pid <= 1 {
            protected.insert(process.pid);
        } else if matches_any(process, DRIVER_PROCESS_NAMES.iter().copied()) {
            protect_with_ancestors(process.pid, &mut protected);
        } else if names.protects(process) {
            protected.insert(process.pid);
        }
    }
    protected
}

// ── Paths ────────────────────────────────────────────────────────────────

/// Whether `path` is `root` or lies below it, compared by whole components.
pub fn path_is_inside(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
}

fn inside_any(path: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| path_is_inside(path, root))
}

/// The spellings a process cwd may use for `root`: as given, its canonical
/// form (resolving symlinks such as macOS's `/var` → `/private/var`), and the
/// `/private` twin of the macOS system symlinks when the root no longer
/// exists to be canonicalized.
pub fn root_aliases(root: &Path, canonical: Option<&Path>) -> Vec<PathBuf> {
    let mut aliases = vec![root.to_path_buf()];
    if let Some(canonical) = canonical {
        aliases.push(canonical.to_path_buf());
    }
    for alias in aliases.clone() {
        if let Ok(rest) = alias.strip_prefix("/private")
            && ["var", "tmp", "etc"]
                .iter()
                .any(|top| rest.starts_with(top))
        {
            aliases.push(Path::new("/").join(rest));
        } else if ["/var", "/tmp", "/etc"]
            .iter()
            .any(|top| alias.starts_with(top))
            && let Ok(rest) = alias.strip_prefix("/")
        {
            aliases.push(Path::new("/private").join(rest));
        }
    }
    let mut seen = HashSet::new();
    aliases.retain(|alias| seen.insert(alias.clone()));
    aliases
}

/// [`root_aliases`] with the canonical form read from disk.
pub fn resolve_root_aliases(root: &Path) -> Vec<PathBuf> {
    root_aliases(root, std::fs::canonicalize(root).ok().as_deref())
}

/// `$HOME`, for [`is_too_broad_root`].
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// Whether a root is too broad to sweep: `/`, the home directory or one of
/// its ancestors. A project tracked at `~` would otherwise make all of
/// `/Users` a development root.
pub fn is_too_broad_root(root: &Path, home: Option<&Path>) -> bool {
    let normal_components = root
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count();
    if normal_components == 0 {
        return true;
    }
    home.is_some_and(|home| home.starts_with(root))
}

// ── Selection ────────────────────────────────────────────────────────────

/// `seeds` plus everything below them (ppid tree) and, for each selected
/// process-group leader (`pgid == pid`, `pgid > 1`, not the snapshot's own
/// group), every member of its group — to a fixed point. Protected processes
/// ([`protected_pids`]) are neither returned nor walked through, so nothing
/// below a protected process is reached via it.
fn expand_tree(snapshot: &ProcessSnapshot, seeds: &[i32], names: &ProtectedNames) -> Vec<i32> {
    let protected = protected_pids(snapshot, names);
    let children = snapshot.children();
    let mut groups: HashMap<i32, Vec<i32>> = HashMap::new();
    for process in &snapshot.processes {
        groups.entry(process.pgid).or_default().push(process.pid);
    }
    let by_pid = snapshot.by_pid();
    let mut selected: Vec<i32> = Vec::new();
    let mut seen: HashSet<i32> = HashSet::new();
    let mut pending: Vec<i32> = seeds.to_vec();
    while let Some(pid) = pending.pop() {
        if pid <= 1 || protected.contains(&pid) || !seen.insert(pid) {
            continue;
        }
        let Some(process) = by_pid.get(&pid) else {
            continue;
        };
        selected.push(pid);
        pending.extend(children.get(&pid).into_iter().flatten().copied());
        if process.pgid == process.pid && process.pgid > 1 && process.pgid != snapshot.own_pgid {
            pending.extend(groups.get(&process.pgid).into_iter().flatten().copied());
        }
    }
    selected.sort_unstable();
    selected
}

/// [`expand_tree`] as entries.
fn expand_unprotected(
    snapshot: &ProcessSnapshot,
    seeds: &[i32],
    names: &ProtectedNames,
) -> Vec<ProcessEntry> {
    snapshot.entries(&expand_tree(snapshot, seeds, names))
}

/// Processes to stop when the checkout at `roots` (all spellings of one
/// directory, see [`root_aliases`]) goes away: every unprotected process whose
/// cwd is inside it, with its descendants and process groups.
pub fn select_under_roots(
    snapshot: &ProcessSnapshot,
    roots: &[PathBuf],
    names: &ProtectedNames,
) -> Vec<ProcessEntry> {
    let seeds: Vec<i32> = snapshot
        .processes
        .iter()
        .filter(|p| p.cwd.as_deref().is_some_and(|cwd| inside_any(cwd, roots)))
        .map(|p| p.pid)
        .collect();
    expand_unprotected(snapshot, &seeds, names)
}

/// Minimum age before the orphan sweep may touch a process.
pub const ORPHAN_MIN_AGE: Duration = Duration::from_secs(60);

fn old_enough(process: &ProcessEntry, now_secs: u64, min_age: Duration) -> bool {
    process
        .started_at
        .is_some_and(|started| now_secs.saturating_sub(started) >= min_age.as_secs())
}

/// Orphans for the periodic sweep: unprotected processes whose cwd was deleted
/// and lay under one of `dev_roots`, with their descendants and process
/// groups. A process younger than `min_age` (or of unknown age) is never
/// included, seed or not; a cwd that still exists never makes a seed.
pub fn select_orphans(
    snapshot: &ProcessSnapshot,
    dev_roots: &[PathBuf],
    now_secs: u64,
    min_age: Duration,
    names: &ProtectedNames,
) -> Vec<ProcessEntry> {
    let seeds: Vec<i32> = snapshot
        .processes
        .iter()
        .filter(|p| p.cwd_deleted)
        .filter(|p| {
            p.cwd
                .as_deref()
                .is_some_and(|cwd| inside_any(cwd, dev_roots))
        })
        .filter(|p| old_enough(p, now_secs, min_age))
        .map(|p| p.pid)
        .collect();
    expand_unprotected(snapshot, &seeds, names)
        .into_iter()
        .filter(|p| old_enough(p, now_secs, min_age))
        .collect()
}

// ── Removed-root registry ────────────────────────────────────────────────

const MAX_REMOVED_ROOTS: usize = 512;

fn removed_roots_store() -> &'static Mutex<Vec<PathBuf>> {
    static STORE: OnceLock<Mutex<Vec<PathBuf>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(Vec::new()))
}

/// Record a checkout this process removed (or saw removed), in every spelling
/// [`resolve_root_aliases`] gives while it still exists. The orphan sweep
/// treats these as development roots for the rest of the process's life.
pub fn remember_removed_root(root: &Path) {
    let aliases = resolve_root_aliases(root);
    let mut store = removed_roots_store().lock();
    for alias in aliases {
        if !store.contains(&alias) {
            store.push(alias);
        }
    }
    let overflow = store.len().saturating_sub(MAX_REMOVED_ROOTS);
    store.drain(..overflow);
}

/// Every root passed to [`remember_removed_root`] so far (bounded, oldest
/// dropped first).
pub fn removed_roots() -> Vec<PathBuf> {
    removed_roots_store().lock().clone()
}

// ── Killing ──────────────────────────────────────────────────────────────

/// Timing of [`kill_processes`].
#[derive(Clone, Copy, Debug)]
pub struct KillOptions {
    /// How long processes get to exit after `SIGTERM`.
    pub term_grace: Duration,
    /// How long `SIGKILL`ed processes get to disappear before counting as
    /// survivors.
    pub kill_grace: Duration,
}

impl Default for KillOptions {
    fn default() -> Self {
        Self {
            term_grace: Duration::from_secs(3),
            kill_grace: Duration::from_secs(1),
        }
    }
}

/// How one process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KillOutcome {
    /// Exited within the grace period after `SIGTERM`.
    Terminated,
    /// Needed `SIGKILL`.
    Killed,
    /// Still alive after `SIGKILL`.
    Survived,
    /// Gone (or its pid reused) before the first signal; never signalled.
    Gone,
    /// No start marker to revalidate the pid with; never signalled.
    Skipped,
}

/// One process [`kill_processes`] handled.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct KilledProcess {
    pub pid: i32,
    pub name: String,
    pub args: String,
    pub cwd: Option<PathBuf>,
    pub outcome: KillOutcome,
}

impl KilledProcess {
    /// Whether this process was actually signalled and is gone.
    pub fn was_stopped(&self) -> bool {
        matches!(self.outcome, KillOutcome::Terminated | KillOutcome::Killed)
    }
}

/// `SIGTERM` every target (then `SIGCONT`, so a stopped one can act on it),
/// poll up to `term_grace` for them to exit, `SIGKILL` the survivors and wait
/// up to `kill_grace`. Every signal is preceded by a start-marker check, so a
/// pid that was reused since the snapshot is never hit.
#[cfg(unix)]
pub fn kill_processes(targets: &[ProcessEntry], options: KillOptions) -> Vec<KilledProcess> {
    use crate::session_backend::{TrackedProcess, same_process_is_alive};

    let report = |p: &ProcessEntry, outcome| KilledProcess {
        pid: p.pid,
        name: p.name.clone(),
        args: p.short_args(),
        cwd: p.cwd.clone(),
        outcome,
    };
    let tracked = |p: &ProcessEntry| {
        p.start_marker.map(|marker| TrackedProcess {
            pid: p.pid,
            start_marker: Some(marker),
        })
    };
    let signal = |process: TrackedProcess, signal: i32| -> bool {
        if !same_process_is_alive(process) {
            return false;
        }
        // SAFETY: `kill(2)` takes plain integers; the pid (> 1, checked by the
        // caller) was just revalidated against its birth marker.
        unsafe { libc::kill(process.pid, signal) == 0 }
    };

    let mut results: Vec<Option<KilledProcess>> = vec![None; targets.len()];
    let mut termed: Vec<(usize, TrackedProcess)> = Vec::new();
    for (index, target) in targets.iter().enumerate() {
        if target.pid <= 1 {
            results[index] = Some(report(target, KillOutcome::Skipped));
            continue;
        }
        let Some(process) = tracked(target) else {
            results[index] = Some(report(target, KillOutcome::Skipped));
            continue;
        };
        if signal(process, libc::SIGTERM) {
            signal(process, libc::SIGCONT);
            termed.push((index, process));
        } else {
            results[index] = Some(report(target, KillOutcome::Gone));
        }
    }

    let alive = |set: &[(usize, TrackedProcess)]| -> Vec<(usize, TrackedProcess)> {
        set.iter()
            .copied()
            .filter(|(_, p)| same_process_is_alive(*p))
            .collect()
    };
    let survivors = wait_until_gone(&termed, options.term_grace, alive);
    let surviving: HashSet<usize> = survivors.iter().map(|(i, _)| *i).collect();
    for (index, _) in &termed {
        if !surviving.contains(index) {
            results[*index] = Some(report(&targets[*index], KillOutcome::Terminated));
        }
    }
    for (_, process) in &survivors {
        signal(*process, libc::SIGKILL);
    }
    let still_alive = wait_until_gone(&survivors, options.kill_grace, alive);
    let unkillable: HashSet<usize> = still_alive.iter().map(|(i, _)| *i).collect();
    for (index, _) in &survivors {
        let outcome = if unkillable.contains(index) {
            KillOutcome::Survived
        } else {
            KillOutcome::Killed
        };
        results[*index] = Some(report(&targets[*index], outcome));
    }
    results.into_iter().flatten().collect()
}

#[cfg(unix)]
fn wait_until_gone<T: Copy>(set: &[T], grace: Duration, alive: impl Fn(&[T]) -> Vec<T>) -> Vec<T> {
    let deadline = std::time::Instant::now() + grace;
    let mut remaining = alive(set);
    while !remaining.is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        remaining = alive(&remaining);
    }
    remaining
}

#[cfg(not(unix))]
pub fn kill_processes(targets: &[ProcessEntry], _options: KillOptions) -> Vec<KilledProcess> {
    targets
        .iter()
        .map(|p| KilledProcess {
            pid: p.pid,
            name: p.name.clone(),
            args: p.short_args(),
            cwd: p.cwd.clone(),
            outcome: KillOutcome::Skipped,
        })
        .collect()
}

/// Stop every unprotected process whose cwd is inside `root` (any spelling,
/// see [`resolve_root_aliases`]), with its descendants and process groups.
/// Call it while `root` still exists, so its canonical form resolves. Refuses
/// a root [`is_too_broad_root`] rejects.
pub fn kill_processes_under(
    root: &Path,
    names: &ProtectedNames,
    options: KillOptions,
) -> Result<Vec<KilledProcess>, String> {
    let roots = resolve_root_aliases(root);
    let home = home_dir();
    if roots.iter().any(|r| is_too_broad_root(r, home.as_deref())) {
        return Err(format!("refusing to sweep {}: too broad", root.display()));
    }
    let snapshot = snapshot()?;
    let targets = select_under_roots(&snapshot, &roots, names);
    if targets.is_empty() {
        return Ok(Vec::new());
    }
    Ok(kill_processes(&targets, options))
}

// ── Snapshot (syscall layer) ─────────────────────────────────────────────

/// Seconds since the Unix epoch.
pub fn now_epoch_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Whether a cwd the kernel reports at `path` was deleted. `identity` is the
/// `(dev, ino)` of the cwd vnode when the platform reports it; `marked_deleted`
/// is Linux's ` (deleted)` suffix. Only a confirmed "not found" or a different
/// directory now at the path counts: an unreadable path is not proof.
#[cfg(unix)]
fn cwd_is_deleted(path: &Path, identity: Option<(u64, u64)>, marked_deleted: bool) -> bool {
    use std::os::unix::fs::MetadataExt;
    if marked_deleted {
        return true;
    }
    match std::fs::metadata(path) {
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        Ok(meta) => identity.is_some_and(|identity| identity != (meta.dev(), meta.ino())),
    }
}

/// The current user's processes, read from the kernel. Fails only when the
/// process table itself cannot be listed.
#[cfg(target_os = "macos")]
pub fn snapshot() -> Result<ProcessSnapshot, String> {
    use crate::macos_proc;
    // SAFETY: `getuid`/`getpid`/`getpgrp` take no arguments and cannot fail.
    let (uid, own_pid, own_pgid) = unsafe { (libc::getuid(), libc::getpid(), libc::getpgrp()) };
    let pids = macos_proc::all_pids().ok_or("could not list processes")?;
    let mut args_buf = Vec::new();
    let mut processes = Vec::new();
    for pid in pids {
        if pid == 0 {
            continue;
        }
        let Some(info) = macos_proc::process_bsd_info(pid) else {
            continue;
        };
        if info.uid != uid || info.zombie {
            continue;
        }
        let cwd = macos_proc::process_cwd(pid);
        let cwd_deleted = cwd.as_ref().is_some_and(|cwd| {
            cwd_is_deleted(&cwd.path, Some((u64::from(cwd.dev), cwd.ino)), false)
        });
        let argv = macos_proc::process_args_with(pid, &mut args_buf)
            .unwrap_or_default()
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        processes.push(ProcessEntry {
            pid: pid as i32,
            ppid: info.ppid as i32,
            pgid: info.pgid as i32,
            start_marker: crate::session_backend::process_start_marker(pid as i32),
            started_at: Some(info.start_secs),
            name: macos_proc::process_name(pid).unwrap_or_default(),
            exe: macos_proc::process_path(pid).map(PathBuf::from),
            argv,
            cwd: cwd.map(|cwd| cwd.path),
            cwd_deleted,
        });
    }
    Ok(ProcessSnapshot {
        own_pid,
        own_pgid,
        processes,
    })
}

/// `(ppid, pgid, state, start_ticks)` from a `/proc/<pid>/stat` line.
#[cfg(any(target_os = "linux", test))]
fn parse_stat_fields(stat: &str) -> Option<(i32, i32, u8, u64)> {
    // `comm` is parenthesized and may contain spaces or `)`.
    let suffix = stat.rsplit_once(") ")?.1;
    let fields: Vec<&str> = suffix.split_whitespace().collect();
    let state = *fields.first()?.as_bytes().first()?; // field 3
    let ppid = fields.get(1)?.parse().ok()?; // field 4
    let pgid = fields.get(2)?.parse().ok()?; // field 5
    let start_ticks = fields.get(19)?.parse().ok()?; // field 22
    Some((ppid, pgid, state, start_ticks))
}

/// A `/proc/<pid>/cwd` link target and whether the kernel marked it deleted.
#[cfg(any(target_os = "linux", test))]
fn split_deleted_suffix(target: &str) -> (&str, bool) {
    match target.strip_suffix(" (deleted)") {
        Some(path) => (path, true),
        None => (target, false),
    }
}

#[cfg(target_os = "linux")]
pub fn snapshot() -> Result<ProcessSnapshot, String> {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: these take no arguments and cannot fail.
    let (uid, own_pid, own_pgid, ticks) = unsafe {
        (
            libc::getuid(),
            libc::getpid(),
            libc::getpgrp(),
            libc::sysconf(libc::_SC_CLK_TCK),
        )
    };
    let boot_time = std::fs::read_to_string("/proc/stat").ok().and_then(|stat| {
        stat.lines()
            .find_map(|line| line.strip_prefix("btime "))
            .and_then(|v| v.trim().parse::<u64>().ok())
    });
    let entries = std::fs::read_dir("/proc").map_err(|e| format!("could not list /proc: {e}"))?;
    let mut processes = Vec::new();
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<i32>().ok())
        else {
            continue;
        };
        let dir = entry.path();
        if std::fs::metadata(&dir).map(|m| m.uid()).ok() != Some(uid) {
            continue;
        }
        let Some(stat) = std::fs::read_to_string(dir.join("stat")).ok() else {
            continue;
        };
        let Some((ppid, pgid, state, start_ticks)) = parse_stat_fields(&stat) else {
            continue;
        };
        if state == b'Z' {
            continue;
        }
        let name = std::fs::read_to_string(dir.join("comm"))
            .map(|n| n.trim_end().to_string())
            .unwrap_or_default();
        let argv = std::fs::read(dir.join("cmdline"))
            .map(|raw| {
                raw.split(|&b| b == 0)
                    .filter(|a| !a.is_empty())
                    .map(|a| String::from_utf8_lossy(a).into_owned())
                    .collect()
            })
            .unwrap_or_default();
        let (cwd, cwd_deleted) = match std::fs::read_link(dir.join("cwd")) {
            Ok(target) => {
                let target = target.to_string_lossy().into_owned();
                let (path, marked) = split_deleted_suffix(&target);
                let path = PathBuf::from(path);
                let identity = std::fs::metadata(dir.join("cwd"))
                    .ok()
                    .map(|m| (m.dev(), m.ino()));
                let deleted = cwd_is_deleted(&path, identity, marked);
                (Some(path), deleted)
            }
            Err(_) => (None, false),
        };
        let started_at = match (boot_time, ticks) {
            (Some(boot), ticks) if ticks > 0 => Some(boot + start_ticks / ticks as u64),
            _ => None,
        };
        processes.push(ProcessEntry {
            pid,
            ppid,
            pgid,
            start_marker: crate::session_backend::process_start_marker(pid),
            started_at,
            name,
            exe: std::fs::read_link(dir.join("exe")).ok(),
            argv,
            cwd,
            cwd_deleted,
        });
    }
    Ok(ProcessSnapshot {
        own_pid,
        own_pgid,
        processes,
    })
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn snapshot() -> Result<ProcessSnapshot, String> {
    Err("process inspection is not supported on this platform".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc_(pid: i32, ppid: i32, name: &str, cwd: Option<&str>) -> ProcessEntry {
        ProcessEntry {
            pid,
            ppid,
            pgid: pid,
            start_marker: Some(pid as u128),
            started_at: Some(1_000),
            name: name.to_string(),
            exe: Some(PathBuf::from(format!("/usr/bin/{name}"))),
            argv: vec![name.to_string()],
            cwd: cwd.map(PathBuf::from),
            cwd_deleted: false,
        }
    }

    fn snap(processes: Vec<ProcessEntry>) -> ProcessSnapshot {
        ProcessSnapshot {
            own_pid: 50,
            own_pgid: 50,
            processes,
        }
    }

    fn pids(entries: &[ProcessEntry]) -> Vec<i32> {
        let mut pids: Vec<i32> = entries.iter().map(|p| p.pid).collect();
        pids.sort_unstable();
        pids
    }

    fn builtin() -> ProtectedNames {
        ProtectedNames::default()
    }

    #[test]
    fn protected_names_match_name_exe_bundle_and_script() {
        let cases = [
            ("claude", None, vec!["claude", "--resume"]),
            (
                "2.1.316",
                Some("/Users/u/.local/share/claude/versions/2.1.316"),
                vec!["claude"],
            ),
            (
                "node",
                Some("/opt/homebrew/bin/node"),
                vec!["node", "/opt/homebrew/bin/codex"],
            ),
            ("codex", None, vec![]),
            ("okena", None, vec![]),
            ("okena-daemon", None, vec![]),
            ("OKENA", None, vec![]),
            ("com.docker.backend", None, vec![]),
            ("Docker Desktop Helper (Renderer)", None, vec![]),
            ("docker-compose", None, vec![]),
            ("dockerd", None, vec![]),
            (
                "vpnkit",
                Some("/Applications/Docker.app/Contents/MacOS/vpnkit"),
                vec![],
            ),
        ];
        for (name, exe, argv) in cases {
            let mut p = proc_(10, 1, name, None);
            p.exe = exe.map(PathBuf::from);
            p.argv = argv.into_iter().map(String::from).collect();
            assert!(builtin().protects(&p), "{name} should be protected");
        }
    }

    #[test]
    fn names_match_whole_words_not_substrings() {
        assert!(token_matches("okena", "okena"));
        assert!(token_matches("okena-daemon", "okena"));
        assert!(token_matches("okena.app", "okena"));
        assert!(token_matches("docker desktop", "docker"));
        assert!(token_matches("com.docker.backend", "com.docker"));
        assert!(!token_matches("okenax", "okena"));
        assert!(!token_matches("vaultwarden", "vault"));
        assert!(!token_matches("dockerfile-lint", "docker"));
        assert!(!token_matches("my-okena", "okena"));
    }

    #[test]
    fn extra_names_are_trimmed_case_insensitive_and_whole_word() {
        let names = ProtectedNames::with_extra([" Vault ", "", "my editor", "vault"]);
        assert_eq!(names.extra, vec!["vault", "my editor"]);
        let vault = proc_(10, 1, "vault", None);
        let vault_agent = proc_(11, 1, "vault-agent", None);
        let vaultwarden = proc_(12, 1, "vaultwarden", None);
        let editor = proc_(13, 1, "My Editor Helper (Renderer)", None);
        assert!(names.protects(&vault));
        assert!(names.protects(&vault_agent));
        assert!(!names.protects(&vaultwarden));
        assert!(names.protects(&editor));
        assert!(!builtin().protects(&vault));
        // The built-ins stay on with extras configured.
        assert!(names.protects(&proc_(14, 1, "okena", None)));
    }

    #[test]
    fn dev_servers_are_not_protected_even_inside_okena_or_claude_paths() {
        let mut p = proc_(10, 1, "node", None);
        p.exe = Some(PathBuf::from("/opt/homebrew/bin/node"));
        p.argv = vec![
            "node".into(),
            "/Users/u/code/okena-wt/claude-fix/node_modules/.bin/vite".into(),
            "--config".into(),
            "/Users/u/code/okena-wt/x/vite.config.ts".into(),
        ];
        p.cwd = Some(PathBuf::from("/Users/u/code/okena-wt/claude-fix"));
        assert!(!builtin().protects(&p));
        let mut flag = proc_(11, 1, "bun", None);
        flag.argv = vec!["bun".into(), "--cwd".into(), "/x/claude".into()];
        assert!(!builtin().protects(&flag));
    }

    #[test]
    fn own_ancestors_driver_ancestors_and_init_are_protected() {
        let s = snap(vec![
            proc_(1, 0, "launchd", None),
            proc_(40, 1, "zsh", None),
            proc_(50, 40, "worker", None), // own pid
            proc_(60, 1, "zsh", Some("/wt")),
            proc_(61, 60, "okena", Some("/wt")),
            proc_(65, 1, "zsh", Some("/wt")),
            proc_(66, 65, "codex", Some("/wt")),
            proc_(70, 1, "zsh", Some("/wt")),
            proc_(71, 70, "dockerd", Some("/wt")),
            proc_(80, 1, "zsh", Some("/wt")),
            proc_(81, 80, "vault", Some("/wt")),
        ]);
        let protected = protected_pids(&s, &ProtectedNames::with_extra(["vault"]));
        for pid in [1, 40, 50, 60, 61, 65, 66, 71, 81] {
            assert!(protected.contains(&pid), "{pid} should be protected");
        }
        // Docker and user names are protected themselves, but do not shield
        // their parents.
        assert!(!protected.contains(&70));
        assert!(!protected.contains(&80));
    }

    #[test]
    fn selection_takes_cwd_matches_descendants_and_groups_minus_protected() {
        let mut group_member = proc_(23, 1, "esbuild", Some("/elsewhere"));
        group_member.pgid = 20;
        let s = snap(vec![
            proc_(1, 0, "launchd", None),
            proc_(20, 1, "node", Some("/wt/a/apps/admin")), // group leader
            proc_(21, 20, "workerd", Some("/tmp")),         // descendant
            proc_(22, 21, "docker", Some("/wt/a")),         // protected descendant
            proc_(24, 22, "vpnkit", Some("/x")),            // below a protected one
            group_member,                                   // same group, reparented
            proc_(30, 1, "node", Some("/wt/ab")),           // sibling prefix, not inside
            proc_(31, 1, "vite", Some("/other")),
        ]);
        let selected = select_under_roots(&s, &[PathBuf::from("/wt/a")], &builtin());
        assert_eq!(pids(&selected), vec![20, 21, 23]);
    }

    #[test]
    fn own_process_group_is_never_expanded() {
        let mut leader = proc_(50, 1, "daemon", None);
        leader.pgid = 50;
        let mut member = proc_(51, 1, "helper", None);
        member.pgid = 50;
        let mut seed = proc_(60, 1, "node", Some("/wt"));
        seed.pgid = 50; // inherited our group
        let s = snap(vec![leader, member, seed]);
        assert_eq!(expand_tree(&s, &[60], &builtin()), vec![60]);
    }

    #[test]
    fn root_aliases_cover_canonical_and_private_twins() {
        let aliases = root_aliases(
            Path::new("/var/folders/x/wt"),
            Some(Path::new("/private/var/folders/x/wt")),
        );
        assert_eq!(
            aliases,
            vec![
                PathBuf::from("/var/folders/x/wt"),
                PathBuf::from("/private/var/folders/x/wt"),
            ]
        );
        let gone = root_aliases(Path::new("/private/tmp/wt"), None);
        assert!(gone.contains(&PathBuf::from("/tmp/wt")));
        let plain = root_aliases(Path::new("/Users/u/wt"), None);
        assert_eq!(plain, vec![PathBuf::from("/Users/u/wt")]);
    }

    #[test]
    fn too_broad_roots() {
        let home = Path::new("/Users/u");
        assert!(is_too_broad_root(Path::new("/"), Some(home)));
        assert!(is_too_broad_root(Path::new("/Users"), Some(home)));
        assert!(is_too_broad_root(Path::new("/Users/u"), Some(home)));
        assert!(!is_too_broad_root(Path::new("/Users/u/code"), Some(home)));
    }

    fn orphan(pid: i32, cwd: &str, deleted: bool, started_at: u64) -> ProcessEntry {
        let mut p = proc_(pid, 1, "node", Some(cwd));
        p.cwd_deleted = deleted;
        p.started_at = Some(started_at);
        p
    }

    #[test]
    fn orphan_selection_rules() {
        let now = 10_000;
        let old = now - 3_600;
        let young = now - 30;
        let mut protected = orphan(14, "/code/app-wt/b", true, old);
        protected.name = "claude".into();
        protected.argv = vec!["claude".into()];
        let mut child = orphan(16, "/somewhere", false, old);
        child.ppid = 10;
        let mut young_child = orphan(17, "/somewhere", false, young);
        young_child.ppid = 10;
        let mut unknown_age = orphan(18, "/code/app-wt/b", true, old);
        unknown_age.started_at = None;
        let s = snap(vec![
            orphan(10, "/code/app-wt/gone", true, old),  // kill
            orphan(11, "/tmp/scratch", true, old),       // deleted, outside dev roots
            orphan(12, "/code/app-wt/live", false, old), // cwd exists
            orphan(13, "/code/app-wt/c", true, young),   // too young
            protected,                                   // protected name
            child,                                       // descendant of 10
            young_child,                                 // young descendant
            unknown_age,                                 // no start time
        ]);
        let selected = select_orphans(
            &s,
            &[PathBuf::from("/code/app-wt")],
            now,
            ORPHAN_MIN_AGE,
            &builtin(),
        );
        assert_eq!(pids(&selected), vec![10, 16]);
    }

    #[test]
    fn linux_stat_and_cwd_parsing() {
        let stat =
            "123 (my (odd) prog) S 1 120 120 0 -1 4194560 0 0 0 0 0 0 0 0 20 0 1 0 98765 0 0";
        assert_eq!(parse_stat_fields(stat), Some((1, 120, b'S', 98765)));
        assert_eq!(split_deleted_suffix("/a/b (deleted)"), ("/a/b", true));
        assert_eq!(split_deleted_suffix("/a/b"), ("/a/b", false));
    }

    #[test]
    fn kill_under_refuses_broad_roots() {
        assert!(kill_processes_under(Path::new("/"), &builtin(), KillOptions::default()).is_err());
        if let Some(home) = home_dir() {
            assert!(kill_processes_under(&home, &builtin(), KillOptions::default()).is_err());
        }
    }

    #[test]
    fn short_args_are_bounded() {
        let mut p = proc_(10, 1, "node", None);
        p.argv = vec!["x".repeat(500)];
        assert!(p.short_args().chars().count() <= 161);
    }

    // ── Real processes (spawned by the test itself) ──────────────────────

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn spawn_sleep(dir: &Path) -> std::process::Child {
        std::process::Command::new("sleep")
            .arg("30")
            .current_dir(dir)
            .spawn()
            .expect("spawn sleep")
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn wait_for_cwd(pid: i32) -> ProcessEntry {
        for _ in 0..100 {
            if let Some(p) = snapshot()
                .unwrap()
                .processes
                .into_iter()
                .find(|p| p.pid == pid && p.cwd.is_some())
                && p.name.contains("sleep")
            {
                return p;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("process {pid} never showed up with a cwd");
    }

    /// Measures what the kernel reports for a cwd that was `rmdir`ed (macOS:
    /// the old path, link count unchanged) and checks `cwd_deleted` catches
    /// it, also once a new directory takes the old path.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn deleted_cwd_is_detected() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("checkout");
        std::fs::create_dir(&dir).unwrap();
        let mut child = spawn_sleep(&dir);
        let pid = child.id() as i32;

        let before = wait_for_cwd(pid);
        assert!(!before.cwd_deleted);
        assert!(path_is_inside(
            before.cwd.as_deref().unwrap(),
            &std::fs::canonicalize(&dir).unwrap()
        ));

        std::fs::remove_dir(&dir).unwrap();
        let after = wait_for_cwd(pid);
        assert!(after.cwd_deleted, "removed cwd not detected: {after:?}");
        // The kernel still names the old location, so dev roots can match it.
        assert!(path_is_inside(
            after.cwd.as_deref().unwrap(),
            &std::fs::canonicalize(base.path()).unwrap()
        ));

        std::fs::create_dir(&dir).unwrap();
        let recreated = wait_for_cwd(pid);
        assert!(
            recreated.cwd_deleted,
            "replaced cwd not detected: {recreated:?}"
        );

        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn kill_processes_under_stops_inside_and_spares_outside() {
        let base = tempfile::tempdir().unwrap();
        let inside_dir = base.path().join("wt").join("apps");
        let outside_dir = base.path().join("other");
        std::fs::create_dir_all(&inside_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();
        let mut inside = spawn_sleep(&inside_dir);
        let mut outside = spawn_sleep(&outside_dir);
        wait_for_cwd(inside.id() as i32);
        wait_for_cwd(outside.id() as i32);

        let report =
            kill_processes_under(&base.path().join("wt"), &builtin(), KillOptions::default())
                .unwrap();
        let stopped: Vec<i32> = report.iter().map(|k| k.pid).collect();
        assert_eq!(stopped, vec![inside.id() as i32], "{report:?}");
        assert_eq!(report[0].outcome, KillOutcome::Terminated);

        // Reaped by us: it exited on SIGTERM.
        let status = inside.wait().unwrap();
        assert!(!status.success());
        assert!(
            outside.try_wait().unwrap().is_none(),
            "outside sleep was killed"
        );
        outside.kill().unwrap();
        outside.wait().unwrap();
    }
}
