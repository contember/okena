//! Find and stop processes left behind in a directory tree.
//!
//! Okena's terminal teardown kills what runs in its own panes, but a process
//! that detached itself (`( cd dir; cmd ) & disown`, a daemonizing dev server)
//! reparents to launchd/init and drops out of every tree Okena walks. This
//! module finds such processes by what they still have in common with the
//! checkout: their current working directory.
//!
//! Layers:
//! - [`snapshot`] reads the process table (current uid only): pid, ppid,
//!   start marker, name, exe, argv, cwd, whether that cwd was deleted, and
//!   whether the process has a controlling terminal.
//! - The selection functions ([`select_under_roots`], [`select_orphans`]) are
//!   pure over a [`ProcessSnapshot`], so the rules are unit-tested with
//!   synthetic tables.
//! - [`kill_processes`] sends `SIGTERM`, waits, then `SIGKILL`s survivors,
//!   revalidating each pid against its start marker before every signal.
//!
//! A process is only ever selected for its own cwd: nothing is taken because
//! its parent or process group was, so a long-lived host that happens to sit
//! in a checkout (a tmux server, an editor) never drags in what it runs for
//! other projects.
//!
//! Protection ([`protected_pids`]): pid ≤ 1, this process and its ancestors,
//! other users' processes (never in a snapshot), anything [`ProtectedNames`]
//! matches ([`BUILTIN_PROTECTED_NAMES`] plus the user's
//! `process_sweep.protected_names`), and the ancestors of an agent or `okena`
//! process (the shell that ran `okena worktree rm` from inside the checkout).
//! The selection functions also skip processes attached to a live terminal
//! ([`attached_pids`]) and applications in an `.app` bundle outside the
//! roots.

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
/// - Terminal multiplexers and session holders (`tmux`, `tmate`, `screen`,
///   `zellij`, `dtach`, `abduco`): their server keeps the cwd it was first
///   started in and hosts sessions of every project.
/// - Editors and IDEs (VS Code and its forks, Zed, Sublime Text, Emacs,
///   JetBrains IDEs) and browsers: one process hosts windows of every
///   project, and it keeps the cwd it was launched from (`code .`,
///   `firefox &`).
pub const BUILTIN_PROTECTED_NAMES: &[&str] = &[
    "okena",
    "claude",
    "codex",
    "docker",
    "dockerd",
    "com.docker",
    // Terminal multiplexers and session holders.
    "tmux",
    "tmate",
    "screen",
    "zellij",
    "dtach",
    "abduco",
    // Editors and IDEs.
    "code",
    "codium",
    "vscodium",
    "cursor",
    "windsurf",
    "zed",
    "zeditor",
    "sublime_text",
    "subl",
    "emacs",
    "idea",
    "webstorm",
    "pycharm",
    "goland",
    "clion",
    "rider",
    "rustrover",
    "phpstorm",
    "rubymine",
    "datagrip",
    "fleet",
    // Browsers.
    "firefox",
    "chrome",
    "chromium",
    "google-chrome",
    "google chrome",
    "brave",
    "msedge",
    "microsoft-edge",
    "microsoft edge",
    "vivaldi",
    "opera",
    "safari",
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
    /// The process has a controlling terminal (an interactive shell, an
    /// editor or a foreground job in a terminal window or Okena pane). A
    /// process whose terminal session ended has none.
    pub has_tty: bool,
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
    pub processes: Vec<ProcessEntry>,
}

impl ProcessSnapshot {
    fn by_pid(&self) -> HashMap<i32, &ProcessEntry> {
        self.processes.iter().map(|p| (p.pid, p)).collect()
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
/// form (resolving symlinks such as macOS's `/var` → `/private/var`), and, on
/// macOS, the `/private` twin of the system symlinks when the root no longer
/// exists to be canonicalized.
pub fn root_aliases(root: &Path, canonical: Option<&Path>) -> Vec<PathBuf> {
    let mut aliases = vec![root.to_path_buf()];
    if let Some(canonical) = canonical {
        aliases.push(canonical.to_path_buf());
    }
    // Linux has no such symlinks: there `/tmp/wt` and `/private/tmp/wt`
    // are different directories.
    if !cfg!(target_os = "macos") {
        let mut seen = HashSet::new();
        aliases.retain(|alias| seen.insert(alias.clone()));
        return aliases;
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

/// The snapshot's own pid and its ancestors.
fn own_chain(snapshot: &ProcessSnapshot, by_pid: &HashMap<i32, &ProcessEntry>) -> HashSet<i32> {
    let mut chain = HashSet::new();
    let mut pid = snapshot.own_pid;
    // Bounded walk: a corrupt table with a ppid cycle must not hang.
    for _ in 0..4096 {
        if !chain.insert(pid) {
            break;
        }
        match by_pid.get(&pid) {
            Some(process) if process.ppid > 0 && process.ppid != pid => pid = process.ppid,
            _ => break,
        }
    }
    chain
}

/// Pids that belong to a live terminal session: the process has a
/// controlling terminal, or one of its ancestors does (a job `setsid`ed from
/// an interactive shell that is still open). Those are the user's interactive
/// work, never a leftover: Okena closes its own panes through terminal
/// teardown, and a process whose terminal session ended has no terminal any
/// more. The snapshot's own process and its ancestors do not count, so a
/// daemon started from a terminal does not shelter everything it spawned.
pub fn attached_pids(snapshot: &ProcessSnapshot) -> HashSet<i32> {
    let by_pid = snapshot.by_pid();
    let own = own_chain(snapshot, &by_pid);
    let mut attached = HashSet::new();
    for process in &snapshot.processes {
        let mut current: &ProcessEntry = process;
        for _ in 0..4096 {
            if own.contains(&current.pid) {
                break;
            }
            if current.has_tty {
                attached.insert(process.pid);
                break;
            }
            match by_pid.get(&current.ppid) {
                Some(parent) if current.ppid > 1 && current.ppid != current.pid => {
                    current = *parent;
                }
                _ => break,
            }
        }
    }
    attached
}

/// Whether the process is an application from an `.app` bundle that lies
/// outside `roots` (macOS GUI apps: editors, browsers, chat clients). An app
/// built inside the checkout (a dev Electron build) is not spared.
fn is_app_outside(process: &ProcessEntry, roots: &[PathBuf]) -> bool {
    process.exe.as_deref().is_some_and(|exe| {
        exe.components().any(|component| {
            component
                .as_os_str()
                .to_string_lossy()
                .to_lowercase()
                .ends_with(".app")
        }) && !inside_any(exe, roots)
    })
}

/// The processes nothing shelters: not protected, not attached to a live
/// terminal, not an application outside `roots`.
fn unsheltered<'a>(
    snapshot: &'a ProcessSnapshot,
    roots: &'a [PathBuf],
    names: &ProtectedNames,
) -> impl Iterator<Item = &'a ProcessEntry> {
    let protected = protected_pids(snapshot, names);
    let attached = attached_pids(snapshot);
    snapshot.processes.iter().filter(move |p| {
        p.pid > 1
            && !protected.contains(&p.pid)
            && !attached.contains(&p.pid)
            && !is_app_outside(p, roots)
    })
}

fn sorted_by_pid(mut entries: Vec<ProcessEntry>) -> Vec<ProcessEntry> {
    entries.sort_unstable_by_key(|p| p.pid);
    entries
}

/// Processes to stop when the checkout at `roots` (all spellings of one
/// directory, see [`root_aliases`]) goes away: every process whose own cwd is
/// inside it, unless protected, attached to a live terminal, or an
/// application outside the checkout. A child that runs elsewhere is not taken
/// with its parent.
pub fn select_under_roots(
    snapshot: &ProcessSnapshot,
    roots: &[PathBuf],
    names: &ProtectedNames,
) -> Vec<ProcessEntry> {
    sorted_by_pid(
        unsheltered(snapshot, roots, names)
            .filter(|p| p.cwd.as_deref().is_some_and(|cwd| inside_any(cwd, roots)))
            .cloned()
            .collect(),
    )
}

/// Minimum age before the orphan sweep may touch a process.
pub const ORPHAN_MIN_AGE: Duration = Duration::from_secs(60);

fn old_enough(process: &ProcessEntry, now_secs: u64, min_age: Duration) -> bool {
    process
        .started_at
        .is_some_and(|started| now_secs.saturating_sub(started) >= min_age.as_secs())
}

/// Processes orphans are reparented to: init/launchd and the per-user service
/// manager, which Linux makes a child subreaper.
const REAPER_NAMES: &[&str] = &["init", "launchd", "systemd"];

/// Whether `process` is a reaper by its exact process or executable name.
/// Not by [`matches_any`]: its argv and whole-word prefix rules would take a
/// live `node init.js` or `systemd-foo` parent for init or systemd.
fn is_reaper(process: &ProcessEntry) -> bool {
    let exe_name = process
        .exe
        .as_deref()
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy().to_lowercase());
    // The exe decides when readable (a `#!` script named `init` reports that
    // name); the user's systemd is not dumpable, so then only the name is left.
    let name = exe_name.unwrap_or_else(|| process.name.to_lowercase());
    REAPER_NAMES.contains(&name.as_str())
}

/// Orphans for the periodic sweep: processes, unsheltered as for
/// [`select_under_roots`], at least `min_age` old (unknown age never
/// qualifies), whose cwd was deleted and lay under one of `dev_roots`, and
/// that are truly orphaned: reparented to init/launchd or a user service
/// manager (or the snapshot's own process), directly or through ancestors
/// that qualify themselves. A process whose live parent is anything else (a
/// shell, an editor, a terminal app) belongs to that parent and is left
/// alone; a cwd that still exists never qualifies.
pub fn select_orphans(
    snapshot: &ProcessSnapshot,
    dev_roots: &[PathBuf],
    now_secs: u64,
    min_age: Duration,
    names: &ProtectedNames,
) -> Vec<ProcessEntry> {
    let qualifying: HashMap<i32, &ProcessEntry> = unsheltered(snapshot, dev_roots, names)
        .filter(|p| p.cwd_deleted)
        .filter(|p| {
            p.cwd
                .as_deref()
                .is_some_and(|cwd| inside_any(cwd, dev_roots))
        })
        .filter(|p| old_enough(p, now_secs, min_age))
        .map(|p| (p.pid, p))
        .collect();
    let by_pid = snapshot.by_pid();
    let orphaned = |process: &ProcessEntry| -> bool {
        let mut current = process;
        for _ in 0..4096 {
            let ppid = current.ppid;
            if ppid <= 1 || ppid == snapshot.own_pid {
                return true;
            }
            if let Some(parent) = qualifying.get(&ppid) {
                current = parent;
                continue;
            }
            // A parent outside the snapshot (another user's, or one that
            // just exited) is not proof of an orphan.
            return by_pid.get(&ppid).is_some_and(|parent| is_reaper(parent));
        }
        false
    };
    sorted_by_pid(
        qualifying
            .values()
            .filter(|p| orphaned(p))
            .map(|p| (*p).clone())
            .collect(),
    )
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
    /// Left the checkout after `SIGTERM` (or its cwd became unreadable), so it
    /// got no `SIGKILL`. Only [`kill_processes_under`] reports this.
    MovedAway,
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
pub fn kill_processes(targets: &[ProcessEntry], options: KillOptions) -> Vec<KilledProcess> {
    kill_processes_while(targets, options, |_| true)
}

/// [`kill_processes`], but a survivor of `SIGTERM` gets `SIGKILL` only when
/// `still_targeted` holds for it at that moment.
#[cfg(unix)]
fn kill_processes_while(
    targets: &[ProcessEntry],
    options: KillOptions,
    still_targeted: impl Fn(&ProcessEntry) -> bool,
) -> Vec<KilledProcess> {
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
    let (survivors, moved_away): (Vec<_>, Vec<_>) = survivors
        .into_iter()
        .partition(|(index, _)| still_targeted(&targets[*index]));
    for (index, process) in &moved_away {
        let outcome = if same_process_is_alive(*process) {
            KillOutcome::MovedAway
        } else {
            KillOutcome::Terminated
        };
        results[*index] = Some(report(&targets[*index], outcome));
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
fn kill_processes_while(
    targets: &[ProcessEntry],
    _options: KillOptions,
    _still_targeted: impl Fn(&ProcessEntry) -> bool,
) -> Vec<KilledProcess> {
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

/// Stop every process [`select_under_roots`] picks for `root` (any spelling,
/// see [`resolve_root_aliases`]). Call it while `root` still exists, so its
/// canonical form resolves. A process that leaves `root` after `SIGTERM` gets
/// no `SIGKILL`. Refuses a root [`is_too_broad_root`] rejects.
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
    Ok(kill_processes_while(&targets, options, |process| {
        current_cwd(process.pid).is_some_and(|cwd| inside_any(&cwd, &roots))
    }))
}

/// The cwd `pid` has now, `None` when it cannot be read.
fn current_cwd(pid: i32) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        crate::macos_proc::process_cwd(u32::try_from(pid).ok()?).map(|cwd| cwd.path)
    }
    #[cfg(target_os = "linux")]
    {
        linux_cwd(Path::new(&format!("/proc/{pid}"))).map(|(cwd, _)| cwd)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = pid;
        None
    }
}

// ── Snapshot (syscall layer) ─────────────────────────────────────────────

/// Whether [`snapshot`] can read the process table on this platform.
pub const SUPPORTED: bool = cfg!(any(target_os = "macos", target_os = "linux"));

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
    // SAFETY: `getuid`/`getpid` take no arguments and cannot fail.
    let (uid, own_pid) = unsafe { (libc::getuid(), libc::getpid()) };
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
        // Read before the cwd and re-checked after it, so a pid reused in
        // between cannot pair this cwd with another process's marker. Its
        // seconds must also match the BSD info read above.
        let start_marker = crate::session_backend::process_start_marker(pid as i32);
        if start_marker.is_some_and(|marker| (marker >> 64) as u64 != info.start_secs) {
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
        if crate::session_backend::process_start_marker(pid as i32) != start_marker {
            continue;
        }
        processes.push(ProcessEntry {
            pid: pid as i32,
            ppid: info.ppid as i32,
            pgid: info.pgid as i32,
            start_marker,
            started_at: Some(info.start_secs),
            name: macos_proc::process_name(pid).unwrap_or_default(),
            exe: macos_proc::process_path(pid).map(PathBuf::from),
            argv,
            cwd: cwd.map(|cwd| cwd.path),
            cwd_deleted,
            has_tty: info.has_tty,
        });
    }
    Ok(ProcessSnapshot { own_pid, processes })
}

/// The `/proc/<pid>/stat` fields the snapshot reads.
#[cfg(any(target_os = "linux", test))]
#[derive(Debug, PartialEq, Eq)]
struct StatFields {
    ppid: i32,
    pgid: i32,
    state: u8,
    /// `tty_nr`: the controlling terminal's device, 0 for none.
    tty_nr: i64,
    start_ticks: u64,
}

#[cfg(any(target_os = "linux", test))]
fn parse_stat_fields(stat: &str) -> Option<StatFields> {
    // `comm` is parenthesized and may contain spaces or `)`.
    let suffix = stat.rsplit_once(") ")?.1;
    let fields: Vec<&str> = suffix.split_whitespace().collect();
    Some(StatFields {
        state: *fields.first()?.as_bytes().first()?, // field 3
        ppid: fields.get(1)?.parse().ok()?,          // field 4
        pgid: fields.get(2)?.parse().ok()?,          // field 5
        tty_nr: fields.get(4)?.parse().ok()?,        // field 7
        start_ticks: fields.get(19)?.parse().ok()?,  // field 22
    })
}

/// A `/proc/<pid>/cwd` link target and whether the kernel marked it deleted.
#[cfg(any(target_os = "linux", test))]
fn split_deleted_suffix(target: &str) -> (&str, bool) {
    match target.strip_suffix(" (deleted)") {
        Some(path) => (path, true),
        None => (target, false),
    }
}

/// The cwd of the process at `/proc/<pid>` and whether it was deleted.
#[cfg(target_os = "linux")]
fn linux_cwd(proc_dir: &Path) -> Option<(PathBuf, bool)> {
    use std::os::unix::fs::MetadataExt;
    let link = proc_dir.join("cwd");
    let target = std::fs::read_link(&link).ok()?;
    let identity = std::fs::metadata(&link).ok().map(|m| (m.dev(), m.ino()));
    // A live directory may itself be named `… (deleted)`: the
    // suffix counts only when the full target is not the cwd.
    let live_at_target = identity.is_some()
        && std::fs::metadata(&target).ok().map(|m| (m.dev(), m.ino())) == identity;
    let target = target.to_string_lossy().into_owned();
    let (path, marked) = if live_at_target {
        (target.as_str(), false)
    } else {
        split_deleted_suffix(&target)
    };
    let path = PathBuf::from(path);
    let deleted = cwd_is_deleted(&path, identity, marked);
    Some((path, deleted))
}

#[cfg(target_os = "linux")]
pub fn snapshot() -> Result<ProcessSnapshot, String> {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: these take no arguments and cannot fail.
    let (uid, own_pid, ticks) = unsafe {
        (
            libc::getuid(),
            libc::getpid(),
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
        let Some(StatFields {
            ppid,
            pgid,
            state,
            tty_nr,
            start_ticks,
        }) = parse_stat_fields(&stat)
        else {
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
        let (cwd, cwd_deleted) = match linux_cwd(&dir) {
            Some((path, deleted)) => (Some(path), deleted),
            None => (None, false),
        };
        // The marker comes from the `stat` read before the cwd; a pid reused
        // since then would pair this cwd with another process's marker.
        let start_marker = Some(u128::from(start_ticks));
        if crate::session_backend::process_start_marker(pid) != start_marker {
            continue;
        }
        let started_at = match (boot_time, ticks) {
            (Some(boot), ticks) if ticks > 0 => Some(boot + start_ticks / ticks as u64),
            _ => None,
        };
        processes.push(ProcessEntry {
            pid,
            ppid,
            pgid,
            start_marker,
            started_at,
            name,
            exe: std::fs::read_link(dir.join("exe")).ok(),
            argv,
            cwd,
            cwd_deleted,
            has_tty: tty_nr != 0,
        });
    }
    Ok(ProcessSnapshot { own_pid, processes })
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
            has_tty: false,
        }
    }

    fn snap(processes: Vec<ProcessEntry>) -> ProcessSnapshot {
        ProcessSnapshot {
            own_pid: 50,
            processes,
        }
    }

    fn tty(mut process: ProcessEntry) -> ProcessEntry {
        process.has_tty = true;
        process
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
    fn builtin_names_cover_multiplexers_editors_and_browsers() {
        let cases = [
            ("tmux", None),
            ("tmux: server", None),
            ("screen", None),
            ("zellij", None),
            ("dtach", None),
            ("Code Helper (Plugin)", None),
            ("code", Some("/usr/share/code/code")),
            ("cursor", None),
            ("zed", None),
            ("emacs", None),
            ("firefox", None),
            ("firefox-esr", None),
            ("chromium", None),
            (
                "Google Chrome Helper",
                Some("/Applications/Google Chrome.app/Contents/MacOS/x"),
            ),
            ("brave", None),
        ];
        for (name, exe) in cases {
            let mut p = proc_(10, 1, name, None);
            p.exe = exe.map(PathBuf::from);
            assert!(builtin().protects(&p), "{name} should be protected");
        }
        for name in ["node", "vite", "codegen", "operator", "screenshot-server"] {
            assert!(!builtin().protects(&proc_(10, 1, name, None)), "{name}");
        }
    }

    #[test]
    fn selection_takes_only_processes_whose_own_cwd_is_inside() {
        let mut group_member = proc_(23, 1, "esbuild", Some("/elsewhere"));
        group_member.pgid = 20;
        let s = snap(vec![
            proc_(1, 0, "launchd", None),
            proc_(20, 1, "node", Some("/wt/a/apps/admin")), // group leader
            proc_(21, 20, "workerd", Some("/tmp")),         // child elsewhere
            proc_(25, 20, "esbuild", Some("/wt/a")),        // child inside
            proc_(22, 21, "docker", Some("/wt/a")),         // protected
            group_member,                                   // same group, elsewhere
            proc_(26, 20, "helper", None),                  // cwd unknown
            proc_(30, 1, "node", Some("/wt/ab")),           // sibling prefix, not inside
            proc_(31, 1, "vite", Some("/other")),
        ]);
        let selected = select_under_roots(&s, &[PathBuf::from("/wt/a")], &builtin());
        assert_eq!(pids(&selected), vec![20, 25]);
    }

    /// A host started from inside the checkout keeps that cwd; what it hosts
    /// for other projects must survive the checkout's removal.
    #[test]
    fn a_host_in_the_checkout_does_not_take_what_it_hosts() {
        let s = snap(vec![
            proc_(1, 0, "launchd", None),
            proc_(20, 1, "tmux", Some("/wt/a")), // multiplexer server
            tty(proc_(21, 20, "zsh", Some("/other"))), // pane of another project
            tty(proc_(22, 21, "vim", Some("/other"))),
            tty(proc_(23, 20, "zsh", Some("/wt/a"))), // pane sitting in the checkout
            proc_(30, 1, "myhost", Some("/wt/a")),    // unknown host, unprotected
            proc_(31, 30, "worker", Some("/project-b")), // its work elsewhere
        ]);
        let selected = select_under_roots(&s, &[PathBuf::from("/wt/a")], &builtin());
        assert_eq!(pids(&selected), vec![30]);
    }

    #[test]
    fn processes_attached_to_a_live_terminal_are_never_selected() {
        let mut detached_from_live_shell = proc_(42, 41, "node", Some("/wt"));
        detached_from_live_shell.pgid = 42; // `setsid node … &`
        let s = snap(vec![
            proc_(1, 0, "launchd", None),
            tty(proc_(40, 1, "login", None)),
            tty(proc_(41, 40, "zsh", Some("/wt"))),
            tty(proc_(43, 41, "vim", Some("/wt"))),
            detached_from_live_shell,
            // The daemon (own pid 50) was started from a terminal: that does
            // not shelter a detached process it spawned.
            tty(proc_(49, 1, "zsh", None)),
            tty(proc_(50, 49, "okena-daemon", None)),
            proc_(51, 50, "sh", Some("/wt")),
            // A job whose terminal session ended has no terminal any more.
            proc_(60, 1, "vite", Some("/wt")),
        ]);
        let attached = attached_pids(&s);
        for pid in [40, 41, 42, 43] {
            assert!(attached.contains(&pid), "{pid} is attached");
        }
        for pid in [51, 60] {
            assert!(!attached.contains(&pid), "{pid} is not attached");
        }
        let selected = select_under_roots(&s, &[PathBuf::from("/wt")], &builtin());
        assert_eq!(pids(&selected), vec![51, 60]);
    }

    #[test]
    fn apps_outside_the_roots_are_spared_dev_builds_inside_are_not() {
        let mut app = proc_(20, 1, "Slack", Some("/wt/a"));
        app.exe = Some(PathBuf::from(
            "/Applications/Slack.app/Contents/MacOS/Slack",
        ));
        let mut dev_build = proc_(21, 1, "Electron", Some("/wt/a"));
        dev_build.exe = Some(PathBuf::from(
            "/wt/a/node_modules/electron/dist/Electron.app/Contents/MacOS/Electron",
        ));
        let s = snap(vec![app, dev_build]);
        let selected = select_under_roots(&s, &[PathBuf::from("/wt/a")], &builtin());
        assert_eq!(pids(&selected), vec![21]);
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
        assert_eq!(
            gone.contains(&PathBuf::from("/tmp/wt")),
            cfg!(target_os = "macos")
        );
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

    fn select(s: &ProcessSnapshot) -> Vec<i32> {
        pids(&select_orphans(
            s,
            &[PathBuf::from("/code/app-wt")],
            10_000,
            ORPHAN_MIN_AGE,
            &builtin(),
        ))
    }

    const OLD: u64 = 10_000 - 3_600;
    const YOUNG: u64 = 10_000 - 30;

    #[test]
    fn orphan_selection_rules() {
        let mut protected = orphan(14, "/code/app-wt/b", true, OLD);
        protected.name = "claude".into();
        protected.argv = vec!["claude".into()];
        let mut child = orphan(16, "/code/app-wt/gone/web", true, OLD);
        child.ppid = 10;
        let mut child_elsewhere = orphan(15, "/somewhere", false, OLD);
        child_elsewhere.ppid = 10;
        let mut young_child = orphan(17, "/code/app-wt/gone", true, YOUNG);
        young_child.ppid = 10;
        let mut unknown_age = orphan(18, "/code/app-wt/b", true, OLD);
        unknown_age.started_at = None;
        let s = snap(vec![
            proc_(1, 0, "launchd", None),
            orphan(10, "/code/app-wt/gone", true, OLD), // kill
            orphan(11, "/tmp/scratch", true, OLD),      // deleted, outside dev roots
            orphan(12, "/code/app-wt/live", false, OLD), // cwd exists
            orphan(13, "/code/app-wt/c", true, YOUNG),  // too young
            protected,                                  // protected name
            child_elsewhere,                            // child, cwd elsewhere
            child,                                      // child of an orphan, deleted cwd
            young_child,                                // young child
            unknown_age,                                // no start time
        ]);
        assert_eq!(select(&s), vec![10, 16]);
    }

    /// A shell (or editor) whose directory was deleted under it is the user's
    /// session, in an Okena pane or another terminal app.
    #[test]
    fn interactive_sessions_in_a_deleted_directory_are_not_orphans() {
        let mut shell = tty(orphan(20, "/code/app-wt/gone", true, OLD));
        shell.ppid = 50; // an Okena pane shell, child of the daemon
        shell.name = "zsh".into();
        let mut editor = tty(orphan(21, "/code/app-wt/gone", true, OLD));
        editor.ppid = 20;
        editor.name = "vim".into();
        let mut server = orphan(22, "/code/app-wt/gone/dist", true, OLD);
        server.ppid = 20; // `python -m http.server &` from that shell
        let s = snap(vec![proc_(1, 0, "launchd", None), shell, editor, server]);
        assert!(select(&s).is_empty(), "{:?}", select(&s));
    }

    #[test]
    fn only_processes_reparented_to_a_reaper_or_the_daemon_are_orphans() {
        let mut systemd = proc_(5, 1, "systemd", None);
        systemd.argv = vec!["/lib/systemd/systemd".into(), "--user".into()];
        let mut under_systemd = orphan(20, "/code/app-wt/gone", true, OLD);
        under_systemd.ppid = 5;
        let mut under_daemon = orphan(21, "/code/app-wt/gone", true, OLD);
        under_daemon.ppid = 50;
        // A live, unprotected, detached parent that does not qualify itself.
        let host = proc_(30, 1, "electron-app", Some("/home/u"));
        let mut under_host = orphan(31, "/code/app-wt/gone", true, OLD);
        under_host.ppid = 30;
        // A parent outside the snapshot (another user's) is no proof.
        let mut under_foreign = orphan(41, "/code/app-wt/gone", true, OLD);
        under_foreign.ppid = 40;
        // Live supervisors whose argv or name only resembles a reaper.
        let mut node_init = proc_(60, 1, "node", Some("/home/u/tools"));
        node_init.argv = vec!["node".into(), "init.js".into()];
        let mut under_node_init = orphan(61, "/code/app-wt/gone", true, OLD);
        under_node_init.ppid = 60;
        let systemd_lookalike = proc_(70, 1, "systemd-foo", None);
        let mut under_lookalike = orphan(71, "/code/app-wt/gone", true, OLD);
        under_lookalike.ppid = 70;
        let mut init_script = proc_(80, 1, "init", Some("/home/u/tools"));
        init_script.exe = Some(PathBuf::from("/usr/bin/node"));
        let mut under_init_script = orphan(81, "/code/app-wt/gone", true, OLD);
        under_init_script.ppid = 80;
        // The user's systemd is not dumpable: no exe, only its name.
        let mut systemd_no_exe = proc_(90, 1, "systemd", None);
        systemd_no_exe.exe = None;
        let mut under_systemd_no_exe = orphan(91, "/code/app-wt/gone", true, OLD);
        under_systemd_no_exe.ppid = 90;
        let s = snap(vec![
            node_init,
            under_node_init,
            systemd_lookalike,
            under_lookalike,
            init_script,
            under_init_script,
            systemd_no_exe,
            under_systemd_no_exe,
            proc_(1, 0, "launchd", None),
            systemd,
            under_systemd,
            under_daemon,
            host,
            under_host,
            under_foreign,
        ]);
        assert_eq!(select(&s), vec![20, 21, 91]);
    }

    #[test]
    fn linux_stat_and_cwd_parsing() {
        let stat =
            "123 (my (odd) prog) S 1 120 120 0 -1 4194560 0 0 0 0 0 0 0 0 20 0 1 0 98765 0 0";
        assert_eq!(
            parse_stat_fields(stat),
            Some(StatFields {
                ppid: 1,
                pgid: 120,
                state: b'S',
                tty_nr: 0,
                start_ticks: 98765,
            })
        );
        let with_tty = "7 (zsh) S 6 7 7 34817 7 4194560 0 0 0 0 0 0 0 0 20 0 1 0 555 0 0";
        assert_eq!(parse_stat_fields(with_tty).map(|f| f.tty_nr), Some(34817));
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
    /// `sleep 30` in `dir`, in a session of its own (no controlling
    /// terminal, like a job whose terminal was closed), so it is selectable
    /// whether or not the test runs in a terminal.
    fn spawn_sleep(dir: &Path) -> std::process::Child {
        let mut command = std::process::Command::new("sleep");
        command.arg("30").current_dir(dir);
        spawn_detached(command)
    }

    /// `script` in `dir`, detached like [`spawn_sleep`], once it created `ready`.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn spawn_script(dir: &Path, script: &str, ready: &Path) -> std::process::Child {
        let mut command = std::process::Command::new("/bin/sh");
        command.args(["-c", script]).current_dir(dir);
        let mut child = spawn_detached(command);
        for _ in 0..250 {
            if ready.exists() {
                return child;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
        panic!("the script never got ready");
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn spawn_detached(mut command: std::process::Command) -> std::process::Child {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setsid` is async-signal-safe and touches no Rust state.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        command.spawn().expect("spawn the process")
    }

    /// One process walks out of the checkout on `SIGTERM`, the other ignores
    /// it and stays: only the second may be `SIGKILL`ed.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_process_that_left_the_root_after_sigterm_is_not_killed() {
        let base = tempfile::tempdir().unwrap();
        let checkout = base.path().join("wt");
        std::fs::create_dir(&checkout).unwrap();
        let mut leaving = spawn_script(
            &checkout,
            "trap 'cd ..' TERM; : > ../leaving; while :; do sleep 0.05; done",
            &base.path().join("leaving"),
        );
        let mut staying = spawn_script(
            &checkout,
            "trap '' TERM; : > ../staying; while :; do sleep 0.05; done",
            &base.path().join("staying"),
        );

        let report = kill_processes_under(
            &checkout,
            &builtin(),
            KillOptions {
                term_grace: Duration::from_secs(1),
                kill_grace: Duration::from_secs(1),
            },
        )
        .unwrap();
        let leaving_alive = leaving.try_wait().unwrap().is_none();
        for child in [&mut leaving, &mut staying] {
            let _ = child.kill();
            let _ = child.wait();
        }

        let outcome = |child: &std::process::Child| {
            report
                .iter()
                .find(|k| k.pid == child.id() as i32)
                .map(|k| k.outcome)
        };
        assert!(leaving_alive, "{report:?}");
        assert_eq!(outcome(&leaving), Some(KillOutcome::MovedAway));
        assert_eq!(outcome(&staying), Some(KillOutcome::Killed));
    }

    /// The orphan sweep's kill has no root to check: its targets' cwd is gone.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_process_in_a_deleted_cwd_is_still_killed() {
        let base = tempfile::tempdir().unwrap();
        let checkout = base.path().join("wt");
        std::fs::create_dir(&checkout).unwrap();
        let mut stubborn = spawn_script(
            &checkout,
            "trap '' TERM; : > ../ready; while :; do sleep 0.05; done",
            &base.path().join("ready"),
        );
        std::fs::remove_dir(&checkout).unwrap();
        let pid = stubborn.id() as i32;
        let target = snapshot()
            .unwrap()
            .processes
            .into_iter()
            .find(|p| p.pid == pid)
            .expect("the script in the snapshot");
        assert!(target.cwd_deleted);

        let report = kill_processes(
            &[target],
            KillOptions {
                term_grace: Duration::from_millis(200),
                kill_grace: Duration::from_secs(1),
            },
        );
        let _ = stubborn.kill();
        let _ = stubborn.wait();
        assert_eq!(report[0].outcome, KillOutcome::Killed);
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
        assert!(!before.has_tty, "a setsid'd process has no terminal");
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

    /// A process in a pty session has a controlling terminal; the snapshot
    /// reports it, so it counts as attached.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_process_on_a_pty_has_a_terminal() {
        use portable_pty::{CommandBuilder, PtySize, native_pty_system};
        let pair = native_pty_system()
            .openpty(PtySize::default())
            .expect("open pty");
        let mut command = CommandBuilder::new("sleep");
        command.arg("30");
        let mut child = pair.slave.spawn_command(command).expect("spawn on pty");
        let pid = child.process_id().expect("pid") as i32;
        let mut seen = None;
        for _ in 0..100 {
            seen = snapshot()
                .unwrap()
                .processes
                .into_iter()
                .find(|p| p.pid == pid && p.name.contains("sleep"));
            if seen.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
        let seen = seen.expect("sleep in the snapshot");
        assert!(seen.has_tty, "{seen:?}");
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
