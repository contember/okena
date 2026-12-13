use crate::backend::{
    LaunchEnvironment, TeardownIncomplete, TerminalLaunchPlan, TerminalSessionTeardown,
    TerminalTeardownRoute,
};
use crate::pane_scope::PaneMemoryLimits;
use crate::pty_write_queue::{PtyWriteQueue, Queued};
use crate::session_backend::SessionCommand;
#[cfg(not(windows))]
use crate::session_backend::get_extended_path;
use crate::session_backend::{ResolvedBackend, SessionBackend};
use crate::shell_config::{ShellCommandExt, ShellType};
use anyhow::Result;
use async_channel::{Receiver, Sender};
use parking_lot::{Condvar, Mutex, RwLock};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
#[cfg(all(test, unix))]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

#[cfg(unix)]
mod cancellable_io;

/// Prefix `cmd`'s argv with the scope launcher. portable-pty's default program
/// is the user's login shell, started with an empty argv; spell it out.
#[cfg(unix)]
fn launch_in_scope(cmd: &mut CommandBuilder, launcher: Vec<String>) {
    let program: Vec<std::ffi::OsString> = if cmd.is_default_prog() {
        vec![cmd.get_shell().into(), "-l".into()]
    } else {
        cmd.get_argv().clone()
    };
    let argv = cmd.get_argv_mut();
    *argv = launcher.into_iter().map(Into::into).collect();
    argv.extend(program);
}

#[cfg(windows)]
fn append_wsl_environment(cmd: &mut CommandBuilder, environment: &[(String, Option<String>)]) {
    if environment.is_empty() {
        return;
    }
    cmd.arg("env");
    for (key, value) in environment {
        match value {
            Some(value) => {
                cmd.arg(format!("{key}={value}"));
            }
            None => {
                cmd.arg("-u");
                cmd.arg(key);
            }
        }
    }
}

/// Trait for broadcasting PTY output to external consumers (e.g. remote WebSocket clients).
/// Implementations must be thread-safe as this is called from PTY reader threads.
pub trait PtyOutputSink: Send + Sync {
    fn publish(&self, terminal_id: String, data: Vec<u8>) -> u64;
    /// `server_owns` is true when the origin's local user currently holds resize
    /// authority. Clients use it to stop re-asserting their own window size and
    /// defer to the origin instead of fighting it back over the next round-trip.
    fn publish_resize(
        &self,
        _terminal_id: String,
        _cols: u16,
        _rows: u16,
        _server_owns: bool,
        _owner_connection_id: Option<String>,
    ) {
    }
}

/// Events from PTY processes
#[derive(Debug)]
pub enum PtyEvent {
    /// Data received from PTY
    Data {
        terminal_id: String,
        generation: PtyGeneration,
        data: Vec<u8>,
        sequence: u64,
    },
    /// PTY process exited
    Exit {
        terminal_id: String,
        generation: PtyGeneration,
        exit_code: Option<u32>,
    },
}

/// Identity of one concrete PTY process attached to a logical terminal ID.
///
/// Logical IDs are reused when reconnecting persistent sessions. The generation
/// prevents delayed events from an older reader/writer pair from affecting the
/// newly attached process with the same terminal ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PtyGeneration(u64);

#[derive(Default)]
struct PtyInstances {
    current: HashMap<String, PtyGeneration>,
    creating: HashMap<String, PtyGeneration>,
    exited: HashMap<String, ExitedPty>,
    pending_session_kills: HashMap<String, usize>,
    backend_reconfiguration: bool,
}

struct ExitedPty {
    generation: PtyGeneration,
    #[cfg(unix)]
    process_session: Option<crate::session_backend::OwnedPtyProcessSession>,
    #[cfg(windows)]
    wsl_distro: Option<String>,
    #[cfg(windows)]
    wsl_backend: Option<ResolvedBackend>,
}

impl ExitedPty {
    fn new(generation: PtyGeneration) -> Self {
        Self {
            generation,
            #[cfg(unix)]
            process_session: None,
            #[cfg(windows)]
            wsl_distro: None,
            #[cfg(windows)]
            wsl_backend: None,
        }
    }
}

impl PtyInstances {
    fn begin_creation(&mut self, terminal_id: &str, generation: PtyGeneration) {
        self.creating.insert(terminal_id.to_string(), generation);
        self.exited.remove(terminal_id);
    }

    fn is_creating(&self, terminal_id: &str, generation: PtyGeneration) -> bool {
        self.creating.get(terminal_id).copied() == Some(generation)
    }

    fn publish(&mut self, terminal_id: &str, generation: PtyGeneration) {
        self.creating.remove(terminal_id);
        self.current.insert(terminal_id.to_string(), generation);
    }

    fn is_current(&self, terminal_id: &str, generation: PtyGeneration) -> bool {
        self.current.get(terminal_id).copied() == Some(generation)
    }

    /// Claim lifecycle handling for this generation exactly once.
    fn claim_exit(&mut self, terminal_id: &str, generation: PtyGeneration) -> bool {
        if !self.is_current(terminal_id, generation) {
            return false;
        }
        self.current.remove(terminal_id);
        self.exited
            .insert(terminal_id.to_string(), ExitedPty::new(generation));
        true
    }

    #[cfg(unix)]
    fn record_exited_process_session(
        &mut self,
        terminal_id: &str,
        generation: PtyGeneration,
        process_session: Option<crate::session_backend::OwnedPtyProcessSession>,
    ) {
        if let Some(exited) = self.exited.get_mut(terminal_id)
            && exited.generation == generation
        {
            exited.process_session = process_session;
        }
    }

    #[cfg(windows)]
    fn record_exited_wsl_metadata(
        &mut self,
        terminal_id: &str,
        generation: PtyGeneration,
        wsl_distro: Option<String>,
        wsl_backend: Option<ResolvedBackend>,
    ) {
        if let Some(exited) = self.exited.get_mut(terminal_id)
            && exited.generation == generation
        {
            exited.wsl_distro = wsl_distro;
            exited.wsl_backend = wsl_backend;
        }
    }

    fn cancel_creation(&mut self, terminal_id: &str, generation: PtyGeneration) {
        if self.is_creating(terminal_id, generation) {
            self.creating.remove(terminal_id);
        }
    }

    fn remove_current(&mut self, terminal_id: &str, generation: PtyGeneration) {
        if self.is_current(terminal_id, generation) {
            self.current.remove(terminal_id);
        }
    }

    fn claim_exited(&mut self, terminal_id: &str, generation: PtyGeneration) -> Option<ExitedPty> {
        if self.exited.get(terminal_id)?.generation != generation {
            return None;
        }
        self.exited.remove(terminal_id)
    }

    fn queue_session_kill(&mut self, terminal_id: &str) {
        *self
            .pending_session_kills
            .entry(terminal_id.to_string())
            .or_default() += 1;
    }

    fn complete_session_kill(&mut self, terminal_id: &str) {
        let Some(pending) = self.pending_session_kills.get_mut(terminal_id) else {
            return;
        };
        *pending = pending.saturating_sub(1);
        if *pending == 0 {
            self.pending_session_kills.remove(terminal_id);
        }
    }

    fn has_pending_session_kill(&self, terminal_id: &str) -> bool {
        self.pending_session_kills.contains_key(terminal_id)
    }
}

/// Shared shutdown coordination between reader/writer threads
struct PtyShutdownState {
    broken: AtomicBool,
    #[cfg(windows)]
    exit_cancel: std::sync::OnceLock<Arc<std::os::windows::io::OwnedHandle>>,
    #[cfg(windows)]
    child_exited: AtomicBool,
    #[cfg(unix)]
    io_waker: Mutex<Option<std::os::unix::net::UnixStream>>,
    terminal_id: String,
    generation: PtyGeneration,
}

impl PtyShutdownState {
    fn new(terminal_id: String, generation: PtyGeneration) -> Self {
        Self {
            broken: AtomicBool::new(false),
            #[cfg(windows)]
            exit_cancel: Default::default(),
            #[cfg(windows)]
            child_exited: AtomicBool::new(false),
            #[cfg(unix)]
            io_waker: Mutex::new(None),
            terminal_id,
            generation,
        }
    }

    fn is_broken(&self) -> bool {
        self.broken.load(Ordering::Relaxed)
    }

    fn mark_broken(&self) {
        #[cfg(not(unix))]
        self.broken.store(true, Ordering::Relaxed);
        #[cfg(windows)]
        if let Some(cancel) = self.exit_cancel.get() {
            use std::os::windows::io::AsRawHandle;
            // SAFETY: shutdown state owns the cancellation event for this PTY.
            unsafe { windows_sys::Win32::System::Threading::SetEvent(cancel.as_raw_handle()) };
        }
        #[cfg(unix)]
        if !self.broken.swap(true, Ordering::Relaxed)
            && let Some(waker) = self.io_waker.lock().as_mut()
        {
            // Nonblocking, one byte only. Leaving it unread wakes both the
            // reader and writer without periodic polling or cross-thread close.
            let _ = waker.write_all(&[1]);
        }
    }

    #[cfg(unix)]
    fn install_io_waker(&self, mut waker: std::os::unix::net::UnixStream) {
        let mut slot = self.io_waker.lock();
        if self.is_broken() {
            let _ = waker.write_all(&[1]);
        }
        *slot = Some(waker);
    }
}

struct PtyReservation<'a> {
    terminal_id: &'a str,
    generation: PtyGeneration,
    instances: &'a Mutex<PtyInstances>,
    changed: &'a Condvar,
    active: bool,
}

impl PtyReservation<'_> {
    fn publish(&mut self) {
        self.active = false;
    }
}

impl Drop for PtyReservation<'_> {
    fn drop(&mut self) {
        if self.active {
            self.instances
                .lock()
                .cancel_creation(self.terminal_id, self.generation);
            self.changed.notify_all();
        }
    }
}

/// Extract a human-readable message from a panic payload
fn format_panic(payload: &dyn std::any::Any) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        s.to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

/// Kill a persistent session and record the outcome against its terminal. A
/// later successful teardown of the same terminal clears an earlier failure.
#[cfg(windows)]
fn record_session_kill(
    tracker: &TeardownTracker,
    terminal_id: &str,
    session_backend: &ResolvedBackend,
    session_name: &str,
) {
    if session_backend.kill_session(session_name) {
        tracker.mark_verified(terminal_id);
    } else {
        tracker.mark_unverified(terminal_id);
    }
}

fn join_reader_handle(reader_handle: Option<JoinHandle<()>>, terminal_id: &str) {
    if let Some(handle) = reader_handle
        && let Err(error) = handle.join()
    {
        log::warn!(
            "PTY reader thread for {} panicked on join: {}",
            terminal_id,
            format_panic(&*error)
        );
    }
}

/// Number of shared teardown worker threads. Bounds how many PTY teardowns
/// (thread joins + `lsof`/`tmux kill-session`/SIGTERM subprocess calls) can run
/// concurrently. On bulk shutdown we enqueue N jobs but only this many run at once,
/// instead of spawning one detached OS thread per `kill()`/`cleanup_exited()` call.
const TEARDOWN_WORKERS: usize = 4;

/// Number of workers allowed to wait for children that ignored termination.
/// This is deliberately separate from `TEARDOWN_WORKERS`: a stuck child must
/// not consume the normal teardown pool, and N stuck children must not create
/// N OS threads.
const REAPER_WORKERS: usize = 2;

#[derive(Clone, Copy)]
struct SessionBackendSelection {
    preference: SessionBackend,
    resolved: ResolvedBackend,
}

/// What a teardown worker should do with a job. Modeling the two paths explicitly
/// keeps the deliberate double-fire behavior (see `kill` / `cleanup_exited`) legible.
enum TeardownKind {
    /// The process already EOF'd (reader saw it); we only reap the reader/writer
    /// threads via `shutdown_handle`. No session kill — there's nothing left to
    /// SIGTERM from our side. Enqueued by `cleanup_exited`.
    ReapOnly,
    /// Kill the underlying session backend (tmux/screen/dtach), and on Windows the
    /// WSL session. Enqueued by `kill`. The job's `handle` may be `None`: that is the
    /// "client already exited (cleanup_exited ran first), SIGTERM the lingering
    /// session/daemon" path — in that case the worker does ONLY the session kill.
    KillSession {
        /// Owning terminal, so a failed kill can be attributed to the exact
        /// terminal a destructive flush later asks about.
        terminal_id: String,
        session_backend: ResolvedBackend,
        session_name: String,
        #[cfg(unix)]
        direct_processes: DirectPtyProcesses,
        /// WSL distro for the session (Windows only).
        #[cfg(windows)]
        wsl_distro: Option<String>,
        /// Resolved WSL backend; when present the kill happens inside WSL (Windows only).
        #[cfg(windows)]
        wsl_backend: Option<ResolvedBackend>,
    },
}

/// What a direct PTY (no session backend) leaves for its teardown to stop.
#[cfg(unix)]
enum DirectPtyProcesses {
    /// This manager owns no PTY for the terminal: it was torn down already, or
    /// this daemon never spawned it. There is nothing left to stop or verify.
    NotOwned,
    /// The PTY exists, but its private process session was not recorded at
    /// spawn, so surviving descendants cannot be ruled out.
    Untracked,
    Session(crate::session_backend::OwnedPtyProcessSession),
}

/// A unit of teardown work handed to the shared worker pool. Everything is owned so
/// the job is `Send` and the workers never touch `PtyManager` state.
struct TeardownJob {
    /// The PTY handle to reap, if we own it. `None` for the `KillSession` path when
    /// `cleanup_exited` already took the handle (double-fire) — then only the session
    /// kill runs.
    handle: Option<PtyHandle>,
    kind: TeardownKind,
    pending_session_kill: Option<PendingSessionKill>,
}

/// A child that ignored termination. The reaper retains the full handle until
/// the child exits and the reader can be joined; it is never dropped live.
struct ReaperJob {
    handle: PtyHandle,
}

struct PendingSessionKill {
    terminal_id: String,
    instances: Arc<Mutex<PtyInstances>>,
    changed: Arc<Condvar>,
}

impl Drop for PendingSessionKill {
    fn drop(&mut self) {
        self.instances
            .lock()
            .complete_session_kill(&self.terminal_id);
        self.changed.notify_all();
    }
}

#[derive(Default)]
struct TeardownTracker {
    pending: Mutex<usize>,
    drained: Condvar,
    /// Terminals whose persistent session could not be verified as gone, so a
    /// process may still own their working directory.
    ///
    /// Deliberately keyed per terminal and never cleared by a flush: a global
    /// one-shot flag both misattributed one terminal's failure to the next
    /// destructive operation and discarded the signal the moment anything read
    /// it, so a second waiter — or a later close of the terminal that actually
    /// failed — saw success. An entry is dropped only when a later teardown of
    /// the same terminal succeeds.
    unverified: Mutex<HashSet<String>>,
}

impl TeardownTracker {
    fn queued(&self) {
        *self.pending.lock() += 1;
    }

    fn completed(&self) {
        let mut pending = self.pending.lock();
        *pending = pending.saturating_sub(1);
        if *pending == 0 {
            self.drained.notify_all();
        }
    }

    fn flush(&self) {
        let mut pending = self.pending.lock();
        while *pending != 0 {
            self.drained.wait(&mut pending);
        }
    }

    fn mark_unverified(&self, terminal_id: &str) {
        self.unverified.lock().insert(terminal_id.to_string());
    }

    fn mark_verified(&self, terminal_id: &str) {
        self.unverified.lock().remove(terminal_id);
    }

    /// Wait for queued teardown to drain, then report which terminals in
    /// `terminal_ids` did not release their session. An empty slice asks only
    /// about the drain. Reading is non-destructive, so concurrent waiters agree.
    fn flush_timeout(
        &self,
        timeout: Duration,
        terminal_ids: &[String],
    ) -> Result<(), TeardownIncomplete> {
        let deadline = std::time::Instant::now() + timeout;
        let mut pending = self.pending.lock();
        while *pending != 0 {
            let now = std::time::Instant::now();
            if now >= deadline {
                return Err(TeardownIncomplete::TimedOut);
            }
            self.drained.wait_for(&mut pending, deadline - now);
        }
        drop(pending);
        let unverified = self.unverified.lock();
        let unreleased: Vec<String> = terminal_ids
            .iter()
            .filter(|id| unverified.contains(*id))
            .cloned()
            .collect();
        if unreleased.is_empty() {
            Ok(())
        } else {
            Err(TeardownIncomplete::Unreleased(unreleased))
        }
    }
}

/// Handle to a single PTY process
struct PtyHandle {
    generation: PtyGeneration,
    /// Taken once to close the PTY and unblock the reader, either on teardown
    /// or when the Windows child has exited.
    master: Option<Box<dyn MasterPty + Send>>,
    child: Box<dyn Child + Send + Sync>,
    /// Private `forkpty` session used to find descendants after the shell exits.
    #[cfg(unix)]
    process_session: Option<crate::session_backend::OwnedPtyProcessSession>,
    /// Bounded write queue drained by the writer thread. Closed idempotently by
    /// teardown and the `Drop` backstop to unblock that thread.
    write_queue: Arc<PtyWriteQueue>,
    /// The manager's clone of the PTY write side. Only the writer thread writes
    /// through it; this clone exists so teardown can close the write side before
    /// waiting for reader EOF (see `shutdown_handle`).
    writer: Option<Arc<Mutex<Box<dyn Write + Send>>>>,
    reader_handle: Option<JoinHandle<()>>,
    writer_handle: Option<JoinHandle<()>>,
    shutdown: Arc<PtyShutdownState>,
    /// WSL distro name if this terminal runs inside WSL (Windows only)
    #[cfg(windows)]
    wsl_distro: Option<String>,
    /// Resolved session backend for WSL terminals (Windows only)
    #[cfg(windows)]
    wsl_backend: Option<ResolvedBackend>,
}

impl Drop for PtyHandle {
    /// Non-blocking teardown backstop.
    ///
    /// The normal teardown path is [`PtyManager::shutdown_handle`], which kills
    /// the child, drops the channel/master, and joins the reader/writer threads.
    /// This `Drop` impl only exists for the off-happy-path case where a handle is
    /// dropped without `shutdown_handle` having run (e.g. a future code path that
    /// removes it from the map directly). In that case we still want the threads
    /// to observe EOF and exit instead of leaking silently.
    ///
    /// It is idempotent (safe to run after `shutdown_handle` already took the
    /// fields) and must NOT block: it signals shutdown, closes the write queue
    /// and drops `master` so the PTY closes, but it does NOT join the threads
    /// and does NOT call `child.kill()` (the PID may have been reaped/recycled).
    fn drop(&mut self) {
        // Signal the reader/writer threads to stop (idempotent: just sets a bool).
        self.shutdown.mark_broken();
        // Closing the queue ends the writer thread's drain; dropping the master
        // unblocks a reader still stuck in `read`. Both are idempotent.
        self.write_queue.close();
        drop(self.master.take());
        // Intentionally do NOT join reader_handle / writer_handle here — a Drop
        // must not block. The threads exit on their own once the queue/master
        // close (or the process exits).
    }
}

/// Manages all PTY processes
pub struct PtyManager {
    terminals: Arc<Mutex<HashMap<String, PtyHandle>>>,
    instances: Arc<Mutex<PtyInstances>>,
    instance_changed: Arc<Condvar>,
    next_generation: AtomicU64,
    event_tx: Sender<PtyEvent>,
    /// Live session route; changed only after every old session is drained.
    session_backend: RwLock<SessionBackendSelection>,
    /// Optional sink for streaming PTY output to external consumers (e.g. remote clients).
    /// Publishing happens directly from reader threads to avoid UI event loop latency.
    output_sink: Arc<Mutex<Option<Arc<dyn PtyOutputSink>>>>,
    /// Environment overrides applied to every spawned PTY. A `None` value removes
    /// the variable from the inherited environment so a stale value (e.g. a
    /// `CLAUDE_CONFIG_DIR` exported in the user's shell that launched Okena)
    /// cannot leak into the terminal.
    launch_env: Mutex<LaunchEnvironment>,
    /// Limits of the systemd scope each new pane runs in. Off until the owner
    /// applies its settings, so a bare manager (tests, tools) spawns unconfined.
    #[cfg(unix)]
    pane_memory: Mutex<PaneMemoryLimits>,
    /// Sender for the shared teardown worker pool. `kill`/`cleanup_exited` enqueue
    /// jobs here instead of spawning a detached thread per call. Wrapped in `Option`
    /// only so `Drop` can `take()` it and close the channel, signaling workers to
    /// drain remaining jobs and exit.
    teardown_tx: Option<Sender<TeardownJob>>,
    /// Manager-owned fixed reaper pool for children that survive initial teardown.
    /// The unbounded queue holds ownership, while `REAPER_WORKERS` bounds threads
    /// that can wait forever. This keeps ordinary shutdown non-blocking while a
    /// destructive flush can observe every live CWD-owning child through the tracker.
    reaper_tx: Option<Sender<ReaperJob>>,
    teardown_tracker: Arc<TeardownTracker>,
    #[cfg(all(test, unix))]
    reaper_worker_count: Arc<AtomicUsize>,
}

impl PtyManager {
    /// Create a new PTY manager with the specified session backend
    pub fn new(backend: SessionBackend) -> (Self, Receiver<PtyEvent>) {
        let (tx, rx) = async_channel::bounded(4096);
        let session_backend = backend.resolve();

        if session_backend.supports_persistence() {
            log::info!("Session persistence enabled with {:?}", session_backend);
        }

        // Clean up stale dtach sockets from previous crashes
        #[cfg(unix)]
        if matches!(session_backend, ResolvedBackend::Dtach)
            && let Err(e) = std::thread::Builder::new()
                .name("dtach-socket-gc".into())
                .spawn(|| {
                    crate::session_backend::cleanup_stale_dtach_sockets();
                })
        {
            log::warn!("failed to spawn dtach cleanup thread: {e}");
        }

        // Drop tty pointers whose device died with a previous run. Backend-
        // independent: every pane publishes one.
        #[cfg(unix)]
        if let Err(e) = std::thread::Builder::new()
            .name("tty-pointer-gc".into())
            .spawn(crate::tty_pointer::sweep_dead)
        {
            log::warn!("failed to spawn tty pointer cleanup thread: {e}");
        }

        let teardown_tracker = Arc::new(TeardownTracker::default());

        // A distinct fixed pool waits for stubborn children. Unlike the normal
        // teardown workers, these may wait forever, so no job is allowed to make
        // a new thread here. The tracker remains pending until each handle exits.
        let (reaper_tx, reaper_rx) = async_channel::unbounded::<ReaperJob>();
        #[cfg(all(test, unix))]
        let reaper_worker_count = Arc::new(AtomicUsize::new(0));
        for i in 0..REAPER_WORKERS {
            let rx = reaper_rx.clone();
            let tracker = Arc::clone(&teardown_tracker);
            #[cfg(all(test, unix))]
            let worker_count = Arc::clone(&reaper_worker_count);
            if let Err(e) = std::thread::Builder::new()
                .name(format!("pty-reaper-{i}"))
                .spawn(move || {
                    #[cfg(all(test, unix))]
                    worker_count.fetch_add(1, Ordering::Release);
                    while let Ok(mut job) = rx.recv_blocking() {
                        let id = job.handle.shutdown.terminal_id.clone();
                        if let Err(wait_error) = job.handle.child.wait() {
                            log::debug!("PTY child {} reaper wait failed: {}", id, wait_error);
                        }
                        join_reader_handle(job.handle.reader_handle.take(), &id);
                        tracker.completed();
                    }
                })
            {
                log::error!("failed to spawn PTY reaper worker {i}: {e}");
            }
        }
        drop(reaper_rx);

        // Shared teardown worker pool. `async-channel` is MPMC, so all workers share
        // one `Receiver` and pull jobs via `recv_blocking`. Unbounded so enqueuing
        // never blocks the GPUI thread; concurrency is bounded by the worker count.
        let (teardown_tx, teardown_rx) = async_channel::unbounded::<TeardownJob>();
        for i in 0..TEARDOWN_WORKERS {
            let rx = teardown_rx.clone();
            let tracker = Arc::clone(&teardown_tracker);
            let reaper_tx = reaper_tx.clone();
            if let Err(e) = std::thread::Builder::new()
                .name(format!("pty-teardown-{i}"))
                .spawn(move || {
                    // Exits when the channel is closed AND drained (Drop closes the
                    // sender, then `recv_blocking` returns Err once buffered jobs run).
                    while let Ok(job) = rx.recv_blocking() {
                        if let Err(panic) = std::panic::catch_unwind(AssertUnwindSafe(|| {
                            Self::run_teardown_job(job, &tracker, Some(&reaper_tx));
                        })) {
                            log::error!("PTY teardown worker panicked: {}", format_panic(&*panic));
                        }
                        tracker.completed();
                    }
                })
            {
                log::error!("failed to spawn teardown worker {i}: {e}");
            }
        }
        // Drop our copy of the receiver so the only receivers are the workers.
        drop(teardown_rx);

        (
            Self {
                terminals: Arc::new(Mutex::new(HashMap::new())),
                instances: Arc::new(Mutex::new(PtyInstances::default())),
                instance_changed: Arc::new(Condvar::new()),
                next_generation: AtomicU64::new(1),
                event_tx: tx,
                session_backend: RwLock::new(SessionBackendSelection {
                    preference: backend,
                    resolved: session_backend,
                }),
                output_sink: Arc::new(Mutex::new(None)),
                launch_env: Mutex::new(Arc::new(|_| Vec::new())),
                #[cfg(unix)]
                pane_memory: Mutex::new(PaneMemoryLimits {
                    enabled: false,
                    ..PaneMemoryLimits::default()
                }),
                teardown_tx: Some(teardown_tx),
                reaper_tx: Some(reaper_tx),
                teardown_tracker,
                #[cfg(all(test, unix))]
                reaper_worker_count,
            },
            rx,
        )
    }

    /// Execute one teardown job on a worker thread. A persistent session is
    /// stopped first, then the attach handle is reaped without blocking a worker
    /// indefinitely on a child that ignores termination.
    fn run_teardown_job(
        mut job: TeardownJob,
        tracker: &Arc<TeardownTracker>,
        reaper_tx: Option<&Sender<ReaperJob>>,
    ) {
        // End persistent sessions before waiting for the attach client. In
        // particular, dtach can otherwise keep its shell (and checkout CWD)
        // alive after the client has been signalled.
        match job.kind {
            // Process already EOF'd; nothing to SIGTERM from our side.
            TeardownKind::ReapOnly => {}
            TeardownKind::KillSession {
                terminal_id,
                session_backend,
                session_name,
                #[cfg(unix)]
                direct_processes,
                #[cfg(windows)]
                wsl_distro,
                #[cfg(windows)]
                wsl_backend,
            } => {
                // On Windows, if this was a WSL terminal with a session backend,
                // kill the session inside WSL instead of on the host.
                #[cfg(windows)]
                if let Some(backend) = wsl_backend {
                    if crate::session_backend::kill_wsl_session(
                        backend,
                        wsl_distro.as_deref(),
                        &session_name,
                    ) {
                        tracker.mark_verified(&terminal_id);
                    } else {
                        tracker.mark_unverified(&terminal_id);
                    }
                } else {
                    record_session_kill(tracker, &terminal_id, &session_backend, &session_name);
                }
                #[cfg(unix)]
                {
                    let released = if session_backend == ResolvedBackend::None {
                        match direct_processes {
                            // Recording nothing keeps an earlier failed teardown
                            // of this terminal blocking destructive flushes.
                            DirectPtyProcesses::NotOwned => None,
                            DirectPtyProcesses::Untracked => Some(false),
                            DirectPtyProcesses::Session(session) => {
                                Some(crate::session_backend::terminate_pty_process_session(
                                    session,
                                    &terminal_id,
                                ))
                            }
                        }
                    } else {
                        Some(session_backend.kill_session(&session_name))
                    };
                    match released {
                        Some(true) => tracker.mark_verified(&terminal_id),
                        Some(false) => tracker.mark_unverified(&terminal_id),
                        None => {}
                    }
                }
            }
        }
        if let Some(handle) = job.handle.take() {
            Self::shutdown_handle(handle, Some(tracker), reaper_tx);
        }
        drop(job.pending_session_kill.take());
    }

    /// Set the output sink for streaming PTY output to external consumers.
    /// Must be called after construction, before spawning terminals.
    pub fn set_output_sink(&self, sink: Arc<dyn PtyOutputSink>) {
        *self.output_sink.lock() = Some(sink);
    }

    /// Replace the environment overrides applied to every spawned PTY.
    pub fn set_launch_environment(&self, environment: LaunchEnvironment) {
        *self.launch_env.lock() = environment;
    }

    /// Replace the memory limits of panes created from now on.
    pub fn set_pane_memory_limits(&self, limits: PaneMemoryLimits) {
        #[cfg(unix)]
        {
            crate::pane_scope::warm_up(&limits);
            *self.pane_memory.lock() = limits;
        }
        // Panes on Windows have no scope.
        #[cfg(not(unix))]
        let _ = limits;
    }

    fn session_backend(&self) -> ResolvedBackend {
        self.session_backend.read().resolved
    }

    pub fn session_backend_preference(&self) -> SessionBackend {
        self.session_backend.read().preference
    }

    /// Prevent new PTYs from selecting the old route while it is drained.
    pub fn begin_session_backend_reconfiguration(&self) -> Result<()> {
        let mut instances = self.instances.lock();
        if instances.backend_reconfiguration {
            anyhow::bail!("terminal backend reconfiguration already in progress");
        }
        instances.backend_reconfiguration = true;
        Ok(())
    }

    /// Confirm that every PTY and queued old-backend teardown has drained.
    pub fn ensure_session_backend_reconfigurable(&self) -> Result<()> {
        if !self.terminals.lock().is_empty() {
            anyhow::bail!("cannot switch session backend while terminals are still active");
        }
        let instances = self.instances.lock();
        if !instances.backend_reconfiguration {
            anyhow::bail!("terminal backend reconfiguration has not started");
        }
        if !instances.current.is_empty()
            || !instances.creating.is_empty()
            || !instances.pending_session_kills.is_empty()
        {
            anyhow::bail!("cannot switch session backend while terminal teardown is pending");
        }
        Ok(())
    }

    /// Apply a new route after [`Self::ensure_session_backend_reconfigurable`].
    pub fn apply_session_backend(&self, preference: SessionBackend) {
        let resolved = preference.resolve();
        *self.session_backend.write() = SessionBackendSelection {
            preference,
            resolved,
        };
        self.cancel_session_backend_reconfiguration();
        if resolved.supports_persistence() {
            log::info!("Session persistence switched to {:?}", resolved);
        }
        #[cfg(unix)]
        if matches!(resolved, ResolvedBackend::Dtach)
            && let Err(error) = std::thread::Builder::new()
                .name("dtach-socket-gc".into())
                .spawn(crate::session_backend::cleanup_stale_dtach_sockets)
        {
            log::warn!("failed to spawn dtach cleanup thread: {error}");
        }
    }

    /// Abort a route migration and allow PTY creation on the unchanged route.
    pub fn cancel_session_backend_reconfiguration(&self) {
        let mut instances = self.instances.lock();
        instances.backend_reconfiguration = false;
        self.instance_changed.notify_all();
    }

    /// Return whether an event belongs to the currently attached PTY instance.
    pub fn is_current_generation(&self, terminal_id: &str, generation: PtyGeneration) -> bool {
        self.instances.lock().is_current(terminal_id, generation)
    }

    /// Return the current generation for diagnostics and event-routing tests.
    pub fn current_generation(&self, terminal_id: &str) -> Option<PtyGeneration> {
        self.instances.lock().current.get(terminal_id).copied()
    }

    /// Create a new terminal with a PTY process (uses system default shell)
    #[allow(dead_code)] // Kept for API compatibility, prefer create_terminal_with_shell
    pub fn create_terminal(&self, cwd: &str) -> Result<String> {
        self.create_terminal_with_shell(cwd, None)
    }

    /// Create a new terminal with a specific shell type
    pub fn create_terminal_with_shell(
        &self,
        cwd: &str,
        shell: Option<&ShellType>,
    ) -> Result<String> {
        let plan = TerminalLaunchPlan::for_shell(shell.cloned().unwrap_or_default());
        self.create_terminal_with_plan(cwd, &plan)
    }

    pub fn create_terminal_with_plan(
        &self,
        cwd: &str,
        plan: &TerminalLaunchPlan,
    ) -> Result<String> {
        let terminal_id = uuid::Uuid::new_v4().to_string();
        self.create_terminal_with_id(&terminal_id, cwd, plan)?;
        Ok(terminal_id)
    }

    /// Create or reconnect to a terminal (uses system default shell)
    /// If terminal_id is provided and session backend supports persistence,
    /// it will try to reconnect to an existing session.
    #[allow(dead_code)] // Kept for API compatibility, prefer create_or_reconnect_terminal_with_shell
    pub fn create_or_reconnect_terminal(
        &self,
        terminal_id: Option<&str>,
        cwd: &str,
    ) -> Result<String> {
        self.create_or_reconnect_terminal_with_shell(terminal_id, cwd, None)
    }

    /// Create or reconnect to a terminal with a specific shell type
    pub fn create_or_reconnect_terminal_with_shell(
        &self,
        terminal_id: Option<&str>,
        cwd: &str,
        shell: Option<&ShellType>,
    ) -> Result<String> {
        let plan = TerminalLaunchPlan::for_shell(shell.cloned().unwrap_or_default());
        self.create_or_reconnect_terminal_with_plan(terminal_id, cwd, &plan)
    }

    pub fn create_or_reconnect_terminal_with_plan(
        &self,
        terminal_id: Option<&str>,
        cwd: &str,
        plan: &TerminalLaunchPlan,
    ) -> Result<String> {
        match terminal_id {
            Some(id) => {
                // Check if we already have this terminal running
                if self.terminals.lock().contains_key(id) {
                    return Ok(id.to_string());
                }
                // Try to reconnect or create with this ID
                self.create_terminal_with_id(id, cwd, plan)?;
                Ok(id.to_string())
            }
            None => self.create_terminal_with_plan(cwd, plan),
        }
    }

    /// Internal: create a terminal with a specific ID
    fn create_terminal_with_id(
        &self,
        terminal_id: &str,
        cwd: &str,
        plan: &TerminalLaunchPlan,
    ) -> Result<()> {
        let generation = PtyGeneration(self.next_generation.fetch_add(1, Ordering::Relaxed));
        let mut instances = self.instances.lock();
        if instances.backend_reconfiguration {
            anyhow::bail!("terminal backend reconfiguration is in progress");
        }
        while instances.has_pending_session_kill(terminal_id)
            || instances.creating.contains_key(terminal_id)
        {
            self.instance_changed.wait(&mut instances);
            if instances.backend_reconfiguration {
                anyhow::bail!("terminal backend reconfiguration is in progress");
            }
        }
        if instances.current.contains_key(terminal_id) {
            if self.terminals.lock().contains_key(terminal_id) {
                return Ok(());
            }
            instances.current.remove(terminal_id);
        }
        instances.begin_creation(terminal_id, generation);
        drop(instances);
        let mut reservation = PtyReservation {
            terminal_id,
            generation,
            instances: &self.instances,
            changed: &self.instance_changed,
            active: true,
        };

        if let ShellType::Program { path, .. } = &plan.route
            && path.trim().is_empty()
        {
            anyhow::bail!("program must not be empty");
        }
        #[cfg(windows)]
        if let ShellType::Program { path, args } = &plan.route {
            match self.session_backend() {
                ResolvedBackend::Psmux { direct_argv: false } => {
                    anyhow::bail!("direct programs require psmux 3.4 or later");
                }
                ResolvedBackend::Psmux { direct_argv: true }
                    if std::iter::once(path)
                        .chain(args)
                        .any(|arg| matches!(arg.as_str(), ";" | "\\;")) =>
                {
                    anyhow::bail!("psmux reserves standalone semicolons as command separators");
                }
                _ => {}
            }
        }

        let pty_system = native_pty_system();
        let pair = pty_system.openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })?;

        // `launch_environment` already carries `OKENA_TERMINAL_ID` (see
        // `terminal_launch_environment`); the agent-status OSC carries it back
        // as `tid=`, which lets the receiving terminal reject a status meant
        // for a different pane. The tty vars below ride the same list for the
        // same reason: under a session backend only what is in it reaches the
        // pane's shell. Okena owns these names, so drop any inherited value.
        let mut launch_environment = self.launch_environment(plan, terminal_id);
        launch_environment.retain(|(key, _)| key != "OKENA_TTY" && key != "OKENA_TTY_FILE");
        // What the checkout this pane starts in was given (a worktree's
        // ports). The launch's own variables win over it.
        for (key, value) in crate::checkout_env::for_cwd(std::path::Path::new(cwd)) {
            if !plan.environment.iter().any(|(own, _)| *own == key) {
                launch_environment.retain(|(existing, _)| *existing != key);
                launch_environment.push((key, Some(value)));
            }
        }
        // Expose the pane's slave pty so agent hooks can emit in-band status
        // updates to it. That is the device senders must PREFER over
        // `/dev/tty`: writing to the slave reaches Okena's own reader, whereas a
        // hook's controlling terminal under tmux/screen is the nested pty, which
        // forwards only a fixed allowlist of OSC numbers that 9001 is not on —
        // and a harness that runs hooks in a new session has no controlling
        // terminal at all.
        //
        // Two vars name it. `$OKENA_TTY` is the path itself, frozen in the
        // pane's environment at first launch, so a pane that outlives Okena
        // (any session backend) keeps naming the old pty forever.
        // `$OKENA_TTY_FILE` points at a file holding the same path that is
        // rewritten here on every spawn: stable enough to capture once, always
        // current when read. Senders should prefer it; `tid=` above is what
        // contains the residual, when even that is stale. See
        // `crate::tty_pointer`.
        #[cfg(unix)]
        if let Some(path) = slave_pty_path(pair.master.as_ref()) {
            if let Some(pointer) = crate::tty_pointer::publish(terminal_id, &path) {
                launch_environment.push((
                    "OKENA_TTY_FILE".to_string(),
                    Some(pointer.to_string_lossy().into_owned()),
                ));
            }
            launch_environment.push(("OKENA_TTY".to_string(), Some(path)));
        }

        // Through `launch_environment` for the same reason as the vars above:
        // a running tmux server may still carry the parent terminal's identity.
        // Profile and plan values win over these defaults.
        for (key, value) in parent_terminal_environment(|name| std::env::var_os(name).is_some()) {
            if !launch_environment
                .iter()
                .any(|(existing, _)| *existing == key)
            {
                launch_environment.push((key, value));
            }
        }

        #[cfg(target_os = "linux")]
        let reattaching_dtach = self.session_backend() == ResolvedBackend::Dtach
            && ResolvedBackend::Dtach
                .socket_path(&ResolvedBackend::Dtach.session_name(terminal_id))
                .is_some_and(|socket| socket.exists());

        #[cfg(unix)]
        if self.session_backend() == ResolvedBackend::Dtach {
            crate::session_backend::prepare_dtach_session(
                &ResolvedBackend::Dtach.session_name(terminal_id),
            );
        }

        // Build command based on session backend and shell config
        #[cfg(unix)]
        let mut cmd = self.build_terminal_command(terminal_id, cwd, plan, &launch_environment);
        #[cfg(windows)]
        let (mut cmd, wsl_distro, wsl_backend) =
            self.build_terminal_command(terminal_id, cwd, plan, &launch_environment);

        // Apply caller-configured env overrides to the PTY unconditionally.
        // These are profile-scoped values (e.g. CLAUDE_CONFIG_DIR) that must
        // override whatever the user's shell rc or the parent process has set.
        // `None` removes the variable so a stale inherited value cannot leak in.
        for (key, val) in &launch_environment {
            match val {
                Some(val) => cmd.env(key, val),
                None => cmd.env_remove(key),
            }
        }

        // Spawn the process
        let child = pair.slave.spawn_command(cmd)?;
        #[cfg(windows)]
        let process = {
            use std::os::windows::io::{BorrowedHandle, OwnedHandle};

            let handle = child
                .as_raw_handle()
                .ok_or_else(|| anyhow::anyhow!("ConPTY child did not provide a process handle"))?;
            // SAFETY: the portable-pty child owns this handle and is still alive here.
            let owned: OwnedHandle =
                unsafe { BorrowedHandle::borrow_raw(handle) }.try_clone_to_owned()?;
            Arc::new(owned)
        };
        #[cfg(windows)]
        drop(pair.slave);
        #[cfg(target_os = "linux")]
        if reattaching_dtach {
            self.adopt_dtach_session(terminal_id);
        }
        #[cfg(unix)]
        let process_session = child
            .process_id()
            .and_then(crate::session_backend::owned_pty_process_session);

        // Get reader and writer. The writer is shared (`Arc<Mutex>`) so query
        // replies can be written synchronously via `write_response`, ahead of the
        // batched writer thread, without racing the querying program's exit.
        let shutdown = Arc::new(PtyShutdownState::new(terminal_id.to_string(), generation));
        #[cfg(unix)]
        let (reader, writer) = cancellable_io::reader_writer(pair.master.as_ref(), &shutdown)?;
        #[cfg(not(unix))]
        let (reader, writer) = (pair.master.try_clone_reader()?, pair.master.take_writer()?);
        let writer: Arc<Mutex<Box<dyn Write + Send>>> = Arc::new(Mutex::new(writer));
        #[cfg(not(windows))]
        let child_pid = child.process_id();
        #[cfg(not(windows))]
        let exit_code = move || child_pid.and_then(wait_for_exit_code);
        #[cfg(windows)]
        let exit_code = {
            let process = Arc::clone(&process);
            move || windows_exit_code(&process)
        };

        // Spawn reader thread with panic guard
        let tx = self.event_tx.clone();
        let id = terminal_id.to_string();
        let reader_shutdown = Arc::clone(&shutdown);
        let output_sink = self.output_sink.lock().clone();
        let reader_instances = Arc::clone(&self.instances);
        let (reader_start_tx, reader_start_rx) = mpsc::channel::<()>();
        let reader_handle = std::thread::Builder::new()
            .name(format!(
                "pty-reader-{}",
                &terminal_id[..8.min(terminal_id.len())]
            ))
            .spawn(move || {
                if reader_start_rx.recv().is_err() {
                    return;
                }
                let tx_panic = tx.clone();
                let shutdown_panic = Arc::clone(&reader_shutdown);
                let id_panic = id.clone();
                if let Err(panic) = std::panic::catch_unwind(AssertUnwindSafe(|| {
                    Self::read_loop(
                        id,
                        reader,
                        tx,
                        reader_shutdown,
                        exit_code,
                        output_sink,
                        reader_instances,
                    );
                })) {
                    log::error!("PTY reader thread panicked: {}", format_panic(&*panic));
                    shutdown_panic.mark_broken();
                    let _ = tx_panic.send_blocking(PtyEvent::Exit {
                        terminal_id: id_panic,
                        generation: shutdown_panic.generation,
                        exit_code: None,
                    });
                }
            })?;

        // Create the write queue and spawn the writer thread with a panic guard
        let write_queue = Arc::new(PtyWriteQueue::new());
        let queue_for_thread = Arc::clone(&write_queue);
        let writer_shutdown = Arc::clone(&shutdown);
        let writer_event_tx = self.event_tx.clone();
        let writer_id = terminal_id.to_string();
        let (writer_start_tx, writer_start_rx) = mpsc::channel::<()>();
        // The batched writer thread shares the writer with `write_response`.
        let writer_for_thread = Arc::clone(&writer);
        let writer_handle = std::thread::Builder::new()
            .name(format!(
                "pty-writer-{}",
                &terminal_id[..8.min(terminal_id.len())]
            ))
            .spawn(move || {
                if writer_start_rx.recv().is_err() {
                    return;
                }
                let tx_panic = writer_event_tx.clone();
                let shutdown_panic = Arc::clone(&writer_shutdown);
                let id_panic = writer_id.clone();
                if let Err(panic) = std::panic::catch_unwind(AssertUnwindSafe(|| {
                    Self::write_loop(
                        writer_for_thread,
                        queue_for_thread,
                        writer_shutdown,
                        writer_event_tx,
                        writer_id,
                    );
                })) {
                    log::error!("PTY writer thread panicked: {}", format_panic(&*panic));
                    shutdown_panic.mark_broken();
                    let _ = tx_panic.send_blocking(PtyEvent::Exit {
                        terminal_id: id_panic,
                        generation: shutdown_panic.generation,
                        exit_code: None,
                    });
                }
            })?;

        #[cfg(windows)]
        let exit_watch_start = {
            use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
            use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
            use windows_sys::Win32::System::Threading::{
                CreateEventW, INFINITE, WaitForMultipleObjects,
            };

            // SAFETY: no custom security attributes and no name. The returned
            // handle is uniquely owned by the caller when creation succeeds.
            let cancel = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            if cancel.is_null() {
                return Err(std::io::Error::last_os_error().into());
            }
            // SAFETY: CreateEventW returned a non-null owned handle.
            let cancel = Arc::new(unsafe { OwnedHandle::from_raw_handle(cancel) });
            shutdown
                .exit_cancel
                .set(Arc::clone(&cancel))
                .map_err(|_| anyhow::anyhow!("ConPTY exit cancellation already initialized"))?;
            let (start_tx, start_rx) = mpsc::channel::<()>();
            let terminals = Arc::downgrade(&self.terminals);
            let shutdown = Arc::clone(&shutdown);
            let id = terminal_id.to_string();
            std::thread::Builder::new()
                .name("pty-exit".into())
                .spawn(move || {
                    if start_rx.recv().is_err() {
                        return;
                    }
                    let handles = [cancel.as_raw_handle(), process.as_raw_handle()];
                    // SAFETY: both handles stay open throughout the wait.
                    let result = unsafe {
                        WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, INFINITE)
                    };
                    if result == WAIT_OBJECT_0 {
                        return;
                    }
                    if result != WAIT_OBJECT_0 + 1 {
                        log::warn!(
                            "ConPTY child wait failed: {}",
                            std::io::Error::last_os_error()
                        );
                        return;
                    }
                    shutdown.child_exited.store(true, Ordering::Release);
                    if let Some(terminals) = terminals.upgrade() {
                        let master = terminals
                            .lock()
                            .get_mut(&id)
                            .filter(|handle| handle.generation == generation)
                            .and_then(|handle| handle.master.take());
                        // ConPTY can keep the output pipe open after the child exits.
                        // Close it outside all locks while the reader drains output; this
                        // also ends other processes still attached to the pseudoconsole.
                        drop(master);
                    }
                })?;
            start_tx
        };

        // Publish the generation and handle before workers can emit events.
        // Taking the locks in lifecycle order keeps exit cleanup from observing a
        // generation without its handle.
        let mut instances = self.instances.lock();
        if !instances.is_creating(terminal_id, generation) {
            drop(instances);
            anyhow::bail!("terminal creation was cancelled before publication");
        }
        self.terminals.lock().insert(
            terminal_id.to_string(),
            PtyHandle {
                generation,
                master: Some(pair.master),
                child,
                #[cfg(unix)]
                process_session,
                write_queue,
                writer: Some(writer),
                reader_handle: Some(reader_handle),
                writer_handle: Some(writer_handle),
                shutdown,
                #[cfg(windows)]
                wsl_distro,
                #[cfg(windows)]
                wsl_backend,
            },
        );
        instances.publish(terminal_id, generation);
        drop(instances);
        reservation.publish();
        self.instance_changed.notify_all();
        let _ = reader_start_tx.send(());
        let _ = writer_start_tx.send(());
        #[cfg(windows)]
        let _ = exit_watch_start.send(());

        Ok(())
    }

    /// A dtach session started before panes ran in scopes (or by an Okena with
    /// them off) keeps running unconfined after a daemon restart reattaches it;
    /// move its programs into a scope. Off the caller's thread: it scans /proc
    /// and calls the user manager.
    #[cfg(target_os = "linux")]
    fn adopt_dtach_session(&self, terminal_id: &str) {
        let limits = self.pane_memory.lock().clone();
        if !limits.enabled {
            return;
        }
        let terminal_id = terminal_id.to_string();
        let spawned = std::thread::Builder::new()
            .name("pane-scope-adopt".to_string())
            .spawn(move || {
                let session = ResolvedBackend::Dtach.session_name(&terminal_id);
                let programs = crate::session_backend::dtach_session_programs(&session);
                crate::pane_scope::adopt_session(&programs, &limits, &terminal_id);
            });
        if let Err(error) = spawned {
            log::warn!("could not start pane scope adoption: {error}");
        }
    }

    fn launch_environment(
        &self,
        plan: &TerminalLaunchPlan,
        terminal_id: &str,
    ) -> Vec<(String, Option<String>)> {
        let launch_env = self.launch_env.lock().clone();
        // With what the launch's own environment arguments set (an agent
        // configured through its environment, see `okena_core::env_arg`).
        terminal_launch_environment(
            &launch_env(plan.project_id.as_deref()),
            &crate::brief_file::launch_environment(plan),
            terminal_id,
        )
    }

    /// Select the command passed to the session manager.
    fn session_command(plan: &TerminalLaunchPlan) -> Option<SessionCommand<'_>> {
        if let Some(command) = &plan.initial_command {
            return Some(SessionCommand::Program {
                program: &command.program,
                args: &command.args,
            });
        }
        let (program, args) = match &plan.route {
            ShellType::Program { path, args } => (path, args),
            // Preserve the original custom-shell handling on each platform.
            #[cfg(windows)]
            ShellType::Custom { path, args } => (path, args),
            #[cfg(unix)]
            ShellType::Custom { args, .. }
                if args.len() == 2 && matches!(args[0].as_str(), "-c" | "-ic") =>
            {
                return Some(SessionCommand::ShellScript(&args[1]));
            }
            // Anything else custom (an agent like `claude <prompt>
            // --mcp-config <file>`, or a user's own shell) is a program with
            // argv. Without this arm it fell through to the backend's default
            // shell: the session opened on a bare prompt, the program never run.
            #[cfg(unix)]
            ShellType::Custom { path, args } => (path, args),
            _ => return None,
        };
        Some(SessionCommand::Program { program, args })
    }

    /// Build the Unix PTY command, including the session manager when configured.
    #[cfg(unix)]
    fn build_terminal_command(
        &self,
        terminal_id: &str,
        cwd: &str,
        plan: &TerminalLaunchPlan,
        launch_environment: &[(String, Option<String>)],
    ) -> CommandBuilder {
        // A brief handed over as a file is read by a wrapper, so the command
        // below does not grow with it (see `brief_file`).
        let resolved = crate::brief_file::resolve_plan(plan);
        let plan = resolved.as_ref().unwrap_or(plan);
        let session_backend = self.session_backend();
        let custom_command = Self::session_command(plan);

        // Cloned out: the first call probes the user manager.
        let pane_memory = self.pane_memory.lock().clone();
        let scope_launcher = crate::pane_scope::scope_command_prefix(&pane_memory, terminal_id);
        // A new session's program starts in the pane's scope, not the session
        // client: a tmux server or dtach master serves other panes or outlives
        // this spawn, and a reattach starts no program.
        let scoped_program = scope_launcher
            .clone()
            .filter(|_| session_backend.supports_persistence())
            .map(|launcher| session_backend.launched_program_argv(launcher, custom_command));
        let custom_command = match &scoped_program {
            Some(argv) => argv
                .split_first()
                .map(|(program, args)| SessionCommand::Program {
                    program: program.as_str(),
                    args,
                }),
            None => custom_command,
        };

        let mut cmd = if let Some((program, args)) = session_backend.build_command_with_custom(
            &session_backend.session_name(terminal_id),
            cwd,
            custom_command,
            launch_environment,
        ) {
            let mut cmd = CommandBuilder::new(program);
            for arg in args {
                cmd.arg(arg);
            }
            // For screen, we need to set cwd separately as it doesn't have -c flag
            if matches!(session_backend, ResolvedBackend::Screen) {
                cmd.cwd(cwd);
            }
            cmd
        } else {
            // No session backend - use shell config or default
            let mut cmd = match &plan.initial_command {
                Some(command) => {
                    let mut cmd = CommandBuilder::new(&command.program);
                    for arg in &command.args {
                        cmd.arg(arg);
                    }
                    cmd.cwd(cwd);
                    cmd
                }
                None => plan.route.build_command(cwd),
            };
            if let Some(launcher) = scope_launcher {
                launch_in_scope(&mut cmd, launcher);
            }
            cmd
        };

        Self::set_terminal_env(&mut cmd, terminal_id);
        cmd
    }

    /// Build the command to run in the terminal (Windows version).
    /// Returns (cmd, wsl_distro, wsl_backend) for WSL session tracking.
    #[cfg(windows)]
    fn build_terminal_command(
        &self,
        terminal_id: &str,
        cwd: &str,
        plan: &TerminalLaunchPlan,
        launch_environment: &[(String, Option<String>)],
    ) -> (CommandBuilder, Option<String>, Option<ResolvedBackend>) {
        use crate::session_backend::resolve_for_wsl;
        use crate::shell_config::windows_path_to_wsl;
        // Windows reads a brief file back into argv (see `brief_file::inline`).
        let resolved = crate::brief_file::resolve_plan(plan);
        let plan = resolved.as_ref().unwrap_or(plan);
        let session_backend = self.session_backend();
        let session_backend_preference = self.session_backend_preference();

        let custom_command = Self::session_command(plan);

        // Wrap a non-WSL shell through the host session backend (psmux) when one
        // is available. WSL terminals get their own per-distro backend below
        // because the daemon must live inside WSL, not on the host.
        let wrap_with_host_backend = |fallback: CommandBuilder| -> CommandBuilder {
            if !session_backend.supports_persistence() {
                return fallback;
            }
            let session_name = session_backend.session_name(terminal_id);
            match session_backend.build_command_with_custom(
                &session_name,
                cwd,
                custom_command,
                launch_environment,
            ) {
                Some((program, args)) => {
                    let program = if matches!(session_backend, ResolvedBackend::Psmux { .. }) {
                        crate::session_backend::psmux_program()
                    } else {
                        program
                    };
                    let mut cmd = CommandBuilder::new(program);
                    for arg in args {
                        cmd.arg(arg);
                    }
                    cmd
                }
                None => fallback,
            }
        };

        let (mut cmd, wsl_distro, wsl_backend) = match &plan.route {
            ShellType::Wsl { distro } => {
                let wsl_backend = resolve_for_wsl(distro.as_deref(), session_backend_preference);
                let session_name = wsl_backend.session_name(terminal_id);
                let wsl_cwd = windows_path_to_wsl(cwd);

                if let Some((program, args)) = wsl_backend.build_wsl_session_command(
                    distro.as_deref(),
                    &session_name,
                    &wsl_cwd,
                    custom_command,
                    launch_environment,
                ) {
                    let mut cmd = CommandBuilder::new(program);
                    for arg in args {
                        cmd.arg(arg);
                    }
                    (cmd, distro.clone(), Some(wsl_backend))
                } else {
                    let mut cmd = ShellType::Wsl {
                        distro: distro.clone(),
                    }
                    .build_command(cwd);
                    if let Some(command) = &plan.initial_command {
                        cmd.arg("--");
                        append_wsl_environment(&mut cmd, launch_environment);
                        cmd.arg(&command.program);
                        for arg in &command.args {
                            cmd.arg(arg);
                        }
                    }
                    (cmd, distro.clone(), None)
                }
            }
            shell_type => {
                let fallback = match &plan.initial_command {
                    Some(command) => {
                        let mut cmd = CommandBuilder::new(&command.program);
                        for arg in &command.args {
                            cmd.arg(arg);
                        }
                        cmd.cwd(cwd);
                        cmd
                    }
                    None => shell_type.build_command(cwd),
                };
                (wrap_with_host_backend(fallback), None, None)
            }
        };

        Self::set_terminal_env(&mut cmd, terminal_id);
        (cmd, wsl_distro, wsl_backend)
    }

    /// Set common terminal environment variables on a command.
    fn set_terminal_env(cmd: &mut CommandBuilder, terminal_id: &str) {
        // Allow processes inside the terminal to identify which Okena terminal they run in
        cmd.env("OKENA_TERMINAL_ID", terminal_id);

        // Set TERM environment variable - required for proper terminal operation
        // especially when running as a macOS app bundle which doesn't inherit shell environment
        cmd.env("TERM", "xterm-256color");
        // COLORTERM enables 24-bit truecolor support in many applications
        cmd.env("COLORTERM", "truecolor");

        // Ensure UTF-8 locale for child processes. macOS app bundles launched from
        // Finder/Spotlight don't inherit shell environment, so LANG defaults to
        // C/POSIX (ASCII-only). This breaks non-ASCII text in shells and CLI tools.
        #[cfg(not(windows))]
        if std::env::var("LANG").is_err() {
            cmd.env("LANG", "en_US.UTF-8");
        }

        // Extend PATH for child processes. Desktop entries and app bundles start
        // with a minimal PATH missing user tools (~/.cargo/bin, ~/.bun/bin, etc.)
        #[cfg(not(windows))]
        cmd.env("PATH", get_extended_path());
    }

    /// Read loop for PTY output
    fn read_loop(
        terminal_id: String,
        mut reader: Box<dyn Read + Send>,
        tx: Sender<PtyEvent>,
        shutdown: Arc<PtyShutdownState>,
        exit_code: impl Fn() -> Option<u32>,
        output_sink: Option<Arc<dyn PtyOutputSink>>,
        instances: Arc<Mutex<PtyInstances>>,
    ) {
        // Use larger buffer like alacritty (they use 1MB, we use 64KB)
        let mut buf = [0u8; 65536];
        loop {
            if shutdown.is_broken() {
                log::debug!("PTY reader {} stopping: shutdown signaled", terminal_id);
                break;
            }
            match reader.read(&mut buf) {
                Ok(0) => {
                    // EOF - process exited, try to get exit code
                    let _ = tx.send_blocking(PtyEvent::Exit {
                        terminal_id,
                        generation: shutdown.generation,
                        exit_code: exit_code(),
                    });
                    break;
                }
                Ok(n) => {
                    if shutdown.is_broken() {
                        break;
                    }
                    let data = buf[..n].to_vec();
                    log::debug!(
                        "PTY {} received {} bytes: {:?}",
                        terminal_id,
                        n,
                        String::from_utf8_lossy(&data[..n.min(100)])
                    );
                    okena_core::latency_probe::daemon_pty_output_received(&terminal_id);
                    // Broadcast to external consumers immediately (bypasses UI event loop)
                    let sequence = {
                        let instances = instances.lock();
                        if !instances.is_current(&terminal_id, shutdown.generation) {
                            break;
                        }
                        output_sink
                            .as_ref()
                            .map_or(0, |sink| sink.publish(terminal_id.clone(), data.clone()))
                    };
                    // send_blocking will block when channel is full (backpressure)
                    if tx
                        .send_blocking(PtyEvent::Data {
                            terminal_id: terminal_id.clone(),
                            generation: shutdown.generation,
                            data,
                            sequence,
                        })
                        .is_err()
                    {
                        // Receiver dropped - app is shutting down
                        break;
                    }
                }
                Err(e) => {
                    if shutdown.is_broken() {
                        break;
                    }
                    log::error!("PTY read error: {}", e);
                    let _ = tx.send_blocking(PtyEvent::Exit {
                        terminal_id,
                        generation: shutdown.generation,
                        exit_code: exit_code(),
                    });
                    break;
                }
            }
        }
    }

    /// Sole IO owner of the PTY write side: it is the only place a write can
    /// block, which is what keeps the queue's producers off a blocking write.
    fn write_loop(
        writer: Arc<Mutex<Box<dyn Write + Send>>>,
        queue: Arc<PtyWriteQueue>,
        shutdown: Arc<PtyShutdownState>,
        event_tx: Sender<PtyEvent>,
        terminal_id: String,
    ) {
        // Loop exits once the queue is closed and drained.
        while let Some(batch) = queue.next_batch() {
            if shutdown.is_broken() {
                break;
            }
            okena_core::latency_probe::daemon_pty_write_started(&terminal_id);
            let mut w = writer.lock();
            let written = w.write_all(&batch).and_then(|_| w.flush());
            drop(w);
            if let Err(e) = written {
                if shutdown.is_broken() {
                    break;
                }
                #[cfg(windows)]
                if shutdown.child_exited.load(Ordering::Acquire) {
                    // Closing ConPTY breaks input while its final output is
                    // still readable. The reader owns the actual exit event.
                    break;
                }
                log::error!("Failed to write to PTY {}: {}", terminal_id, e);
                shutdown.mark_broken();
                let _ = event_tx.send_blocking(PtyEvent::Exit {
                    terminal_id,
                    generation: shutdown.generation,
                    exit_code: None,
                });
                break;
            }
            okena_core::latency_probe::daemon_pty_write_completed(&terminal_id);
        }
    }

    /// Send input to a terminal.
    ///
    /// Queued for the writer thread; this never waits on the PTY itself.
    pub fn send_input(&self, terminal_id: &str, data: &[u8]) {
        if let Some(handle) = self.terminals.lock().get(terminal_id) {
            okena_core::latency_probe::daemon_pty_queued(terminal_id);
            if handle.write_queue.push_input(data) == Queued::Full {
                log::warn!(
                    "dropped {} input byte(s) for PTY {}: the child is not draining its input",
                    data.len(),
                    terminal_id
                );
            }
        }
    }

    /// Queue a query reply on the writer's priority lane, ahead of pending
    /// input. This shrinks the window between a program's Device-Attributes /
    /// cursor query and its exit back to the shell, so the reply reaches the
    /// program instead of leaking to the shell prompt (e.g. a stray `6c` after
    /// closing nvim). A reply is parsed on the authoritative reactor, so this
    /// must never touch the PTY write side — a child that stopped reading would
    /// otherwise park the reactor behind a paste already in flight.
    pub fn write_response(&self, terminal_id: &str, data: &[u8]) {
        if let Some(handle) = self.terminals.lock().get(terminal_id)
            && handle.write_queue.push_response(data) == Queued::Full
        {
            log::debug!(
                "dropped {} reply byte(s) for PTY {}: reply lane is full",
                data.len(),
                terminal_id
            );
        }
    }

    /// Resize a terminal
    pub fn resize(&self, terminal_id: &str, cols: u16, rows: u16) {
        if let Some(handle) = self.terminals.lock().get(terminal_id)
            && let Some(master) = handle.master.as_ref()
            && let Err(e) = master.resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
        {
            log::error!("Failed to resize PTY: {}", e);
        }
        // Notify remote clients about the resize so they can update their grids.
        // Carry the current resize authority so a client knows whether this
        // resize comes from the origin's local user reclaiming control — in
        // which case the client must stop re-asserting its own size.
        if let Some(sink) = self.output_sink.lock().as_ref() {
            let authority = crate::terminal::resize_authority_snapshot(terminal_id);
            log::debug!(
                "pty resize publish: terminal={terminal_id} {cols}x{rows} local={} owner={:?}",
                authority.local,
                authority.remote_owner_id
            );
            sink.publish_resize(
                terminal_id.to_string(),
                cols,
                rows,
                authority.local,
                authority.remote_owner_id,
            );
        }
    }

    /// Kill a terminal
    /// Also kills the underlying tmux/screen session if applicable
    pub fn kill(&self, terminal_id: &str) {
        let (handle, exited) = {
            let mut instances = self.instances.lock();
            while instances.creating.contains_key(terminal_id) {
                self.instance_changed.wait(&mut instances);
            }
            let mut terminals = self.terminals.lock();
            let handle = terminals.remove(terminal_id);
            if let Some(handle) = handle.as_ref() {
                instances.remove_current(terminal_id, handle.generation);
            }
            let exited = instances.exited.remove(terminal_id);
            instances.queue_session_kill(terminal_id);
            (handle, exited)
        };
        self.enqueue_session_kill(terminal_id, handle, exited);
    }

    /// Kill a persisted session using its load-time route when no PTY exists.
    pub fn kill_session(&self, teardown: &TerminalSessionTeardown) {
        match &teardown.route {
            TerminalTeardownRoute::Host => self.kill(&teardown.terminal_id),
            #[cfg(windows)]
            TerminalTeardownRoute::Wsl { distro, backend } => {
                let (handle, exited) = {
                    let mut instances = self.instances.lock();
                    while instances.creating.contains_key(&teardown.terminal_id) {
                        self.instance_changed.wait(&mut instances);
                    }
                    let mut terminals = self.terminals.lock();
                    let handle = terminals.remove(&teardown.terminal_id);
                    if let Some(handle) = handle.as_ref() {
                        instances.remove_current(&teardown.terminal_id, handle.generation);
                    }
                    let exited = instances.exited.remove(&teardown.terminal_id);
                    instances.queue_session_kill(&teardown.terminal_id);
                    (handle, exited)
                };
                self.enqueue_session_kill_with_route(
                    &teardown.terminal_id,
                    handle,
                    exited,
                    distro.clone(),
                    *backend,
                );
            }
        }
    }

    /// Kill the persistent session only if this exact exited generation still
    /// owns the logical terminal ID. A reconnect either replaces the exit claim
    /// or waits for the queued backend kill to finish.
    pub fn kill_exited(&self, terminal_id: &str, generation: PtyGeneration) -> bool {
        let (handle, exited) = {
            let mut instances = self.instances.lock();
            let Some(exited) = instances.claim_exited(terminal_id, generation) else {
                return false;
            };
            let mut terminals = self.terminals.lock();
            let handle = terminals
                .get(terminal_id)
                .is_some_and(|handle| handle.generation == generation)
                .then(|| terminals.remove(terminal_id))
                .flatten();
            instances.queue_session_kill(terminal_id);
            (handle, exited)
        };
        self.enqueue_session_kill(terminal_id, handle, Some(exited));
        true
    }

    fn enqueue_session_kill(
        &self,
        terminal_id: &str,
        handle: Option<PtyHandle>,
        exited: Option<ExitedPty>,
    ) {
        let session_backend = self.session_backend();
        let session_name = session_backend.session_name(terminal_id);

        #[cfg(unix)]
        let direct_processes = if handle.is_none() && exited.is_none() {
            DirectPtyProcesses::NotOwned
        } else {
            handle
                .as_ref()
                .and_then(|handle| handle.process_session)
                .or_else(|| exited.as_ref().and_then(|exited| exited.process_session))
                .map_or(DirectPtyProcesses::Untracked, DirectPtyProcesses::Session)
        };
        // The pane is going away for good — its pointer must not outlive it and
        // name a pty number the next pane inherits.
        #[cfg(unix)]
        crate::tty_pointer::revoke(terminal_id);

        // Read WSL info before moving the handle
        #[cfg(windows)]
        let (wsl_distro, wsl_backend) = Self::wsl_teardown_target(handle.as_ref(), exited.as_ref());

        let job = TeardownJob {
            handle,
            kind: TeardownKind::KillSession {
                terminal_id: terminal_id.to_string(),
                session_backend,
                session_name,
                #[cfg(unix)]
                direct_processes,
                #[cfg(windows)]
                wsl_distro,
                #[cfg(windows)]
                wsl_backend,
            },
            pending_session_kill: Some(PendingSessionKill {
                terminal_id: terminal_id.to_string(),
                instances: Arc::clone(&self.instances),
                changed: Arc::clone(&self.instance_changed),
            }),
        };
        self.enqueue_teardown(job);
    }

    #[cfg(windows)]
    fn enqueue_session_kill_with_route(
        &self,
        terminal_id: &str,
        handle: Option<PtyHandle>,
        _exited: Option<ExitedPty>,
        wsl_distro: Option<String>,
        wsl_backend: ResolvedBackend,
    ) {
        let session_name = wsl_backend.session_name(terminal_id);
        self.enqueue_teardown(TeardownJob {
            handle,
            kind: TeardownKind::KillSession {
                terminal_id: terminal_id.to_string(),
                session_backend: self.session_backend(),
                session_name,
                wsl_distro,
                wsl_backend: Some(wsl_backend),
            },
            pending_session_kill: Some(PendingSessionKill {
                terminal_id: terminal_id.to_string(),
                instances: Arc::clone(&self.instances),
                changed: Arc::clone(&self.instance_changed),
            }),
        });
    }

    #[cfg(windows)]
    fn wsl_teardown_target(
        handle: Option<&PtyHandle>,
        exited: Option<&ExitedPty>,
    ) -> (Option<String>, Option<ResolvedBackend>) {
        let distro = handle
            .and_then(|handle| handle.wsl_distro.clone())
            .or_else(|| exited.and_then(|exited| exited.wsl_distro.clone()));
        let backend = handle
            .and_then(|handle| handle.wsl_backend)
            .or_else(|| exited.and_then(|exited| exited.wsl_backend));
        (distro, backend)
    }

    /// Hand a teardown job to the shared worker pool. If the channel is closed
    /// (only happens once `Drop` has taken the sender during quit), run the teardown
    /// inline so a handle is never silently leaked — better to block briefly on the
    /// calling thread than to drop reader/writer threads on the floor.
    fn enqueue_teardown(&self, job: TeardownJob) {
        self.teardown_tracker.queued();
        match self.teardown_tx.as_ref() {
            Some(tx) => {
                if let Err(e) = tx.send_blocking(job) {
                    log::warn!("teardown channel closed; running teardown inline");
                    self.run_tracked_teardown(e.into_inner());
                }
            }
            // Sender already taken by Drop — fall back to inline teardown.
            None => {
                self.run_tracked_teardown(job);
            }
        }
    }

    fn run_tracked_teardown(&self, job: TeardownJob) {
        if let Err(panic) = std::panic::catch_unwind(AssertUnwindSafe(|| {
            Self::run_teardown_job(job, &self.teardown_tracker, self.reaper_tx.as_ref())
        })) {
            log::error!("PTY teardown panicked: {}", format_panic(&*panic));
        }
        self.teardown_tracker.completed();
    }

    /// Block until every teardown job queued before this call has completed.
    ///
    /// Normal kill paths remain asynchronous; graceful shutdown calls this once
    /// after enqueueing the persistent-session kills it must not abandon.
    pub fn flush_teardown(&self) {
        self.teardown_tracker.flush();
    }

    /// Wait only a bounded interval for queued teardown and detached reapers.
    ///
    /// An error means the wait timed out, or some of `terminal_ids` could not be
    /// verified as having released their persistent session — i.e. a process
    /// may still own its former working directory. Pass the terminals the caller
    /// is about to delete; an empty slice asks only about the drain.
    pub fn flush_teardown_with_timeout(
        &self,
        timeout: Duration,
        terminal_ids: &[String],
    ) -> Result<(), TeardownIncomplete> {
        self.teardown_tracker.flush_timeout(timeout, terminal_ids)
    }

    /// Perform coordinated shutdown of a single PTY handle
    fn shutdown_handle(
        mut handle: PtyHandle,
        tracker: Option<&Arc<TeardownTracker>>,
        reaper_tx: Option<&Sender<ReaperJob>>,
    ) {
        let id = handle.shutdown.terminal_id.clone();

        // 1. Signal shutdown to threads
        handle.shutdown.mark_broken();

        // 2. Kill child process - closes PTY slave, reader gets EOF
        if let Err(e) = handle.child.kill() {
            log::warn!("Failed to kill PTY process {}: {}", id, e);
        }

        // 3. Close the write queue - the writer thread drains and exits
        handle.write_queue.close();

        // 4. Drop master - safety net to unblock reader if still stuck
        drop(handle.master.take());

        // 5. Join writer thread (should exit quickly after the queue closes), then
        // close the manager's writer clone. Keeping this clone alive while
        // waiting for the child leaves the PTY master open and can prevent
        // session clients such as dtach from completing their exit.
        if let Some(h) = handle.writer_handle.take()
            && let Err(e) = h.join()
        {
            log::warn!("PTY writer thread panicked on join: {}", format_panic(&*e));
        }
        drop(handle.writer.take());

        // 6. Decide whether the child has exited BEFORE joining the reader. A
        // child that ignores termination can retain its slave PTY indefinitely,
        // which in turn keeps the reader blocked; joining it here would consume
        // one of the bounded teardown workers forever.
        match handle.child.try_wait() {
            Ok(Some(_)) => {
                // Exit is confirmed, so EOF should be available after every
                // manager-held master clone above was dropped. Joining here keeps
                // normal teardown synchronous and catches reader panics.
                join_reader_handle(handle.reader_handle.take(), &id);
            }
            Err(e) => {
                // An indeterminate child status must not synchronously join the
                // reader: a transient wait error can still leave both child and
                // reader live. Retain the handle in the bounded reaper instead.
                log::debug!("PTY child {} status is indeterminate: {}", id, e);
                Self::retain_in_reaper(handle, &id, tracker, reaper_tx);
            }
            Ok(None) => {
                // Transfer the still-live handle to the manager-owned fixed reaper
                // pool. The extra tracker count is the destructive-operation gate:
                // worktree removal may proceed only after this child exits and its
                // reader has joined. Normal manager Drop never flushes this count.
                Self::retain_in_reaper(handle, &id, tracker, reaper_tx);
            }
        }
    }

    /// Hand a possibly-live handle to the bounded reaper pool. The tracker count
    /// is taken only while a reaper owns the job, so `queued`/`completed` can
    /// never disagree — an uncounted job would let a destructive flush finish
    /// early, and an unmatched count would hang it forever.
    fn retain_in_reaper(
        handle: PtyHandle,
        id: &str,
        tracker: Option<&Arc<TeardownTracker>>,
        reaper_tx: Option<&Sender<ReaperJob>>,
    ) {
        let Some(tx) = reaper_tx else {
            // Reachable from direct unit-test helpers and from teardown that
            // races manager Drop. Keep the handle alive rather than silently
            // dropping a CWD-owning child.
            log::error!("PTY reaper unavailable for {}; retaining live handle", id);
            std::mem::forget(handle);
            return;
        };
        if let Some(tracker) = tracker {
            tracker.queued();
        }
        if let Err(error) = tx.send_blocking(ReaperJob { handle }) {
            // A live handle must never fall through to PtyHandle::Drop. A closed
            // reaper queue can only occur during manager drop; retain it until
            // process exit rather than blocking shutdown, and release the count
            // again because no reaper will ever complete it.
            if let Some(tracker) = tracker {
                tracker.completed();
            }
            log::error!("PTY reaper queue closed for {}; retaining live handle", id);
            std::mem::forget(error.into_inner());
        }
    }

    /// Detach from all terminals without killing sessions
    /// Sessions will persist and can be reconnected on next app start
    pub fn detach_all(&self) {
        // Drain all handles in lifecycle lock order, then release both locks
        // before joining worker threads.
        let mut instances = self.instances.lock();
        let handles: Vec<PtyHandle> = self.terminals.lock().drain().map(|(_, h)| h).collect();
        for handle in &handles {
            instances.remove_current(&handle.shutdown.terminal_id, handle.generation);
        }
        drop(instances);
        for handle in handles {
            // Pass the tracker even though only `Drop` calls this today: a
            // handle that reaches the reaper is always counted there, so the
            // pair can never disagree if this is ever wired to a live path.
            Self::shutdown_handle(
                handle,
                Some(&self.teardown_tracker),
                self.reaper_tx.as_ref(),
            );
        }
    }

    /// Every terminal with a live PTY, in no particular order.
    pub fn terminal_ids(&self) -> Vec<String> {
        self.terminals.lock().keys().cloned().collect()
    }

    /// Get the shell process PID for a terminal
    pub fn get_shell_pid(&self, terminal_id: &str) -> Option<u32> {
        self.terminals
            .lock()
            .get(terminal_id)
            .and_then(|h| h.child.process_id())
    }

    /// Get the real foreground shell pid for this terminal, resolving through
    /// session-backend proxies (dtach / tmux). For plain PTYs this is the same
    /// as `get_shell_pid`. For dtach, walks from the daemon to its direct child
    /// (the actual shell). For tmux, the pane pid returned by `list-panes` IS
    /// the shell pid. Callers get a pid they can pgrep / `/proc`-inspect for
    /// running children.
    pub fn get_foreground_shell_pid(&self, terminal_id: &str) -> Option<u32> {
        #[cfg(unix)]
        {
            match self.session_backend() {
                ResolvedBackend::Dtach => {
                    if let Some(daemon) =
                        self.get_dtach_service_pids(terminal_id).into_iter().next()
                    {
                        return first_proc_child(daemon).or(Some(daemon));
                    }
                }
                ResolvedBackend::Tmux => {
                    if let Some(pane) = self.get_tmux_service_pids(terminal_id).into_iter().next() {
                        return Some(pane);
                    }
                }
                _ => {}
            }
        }
        self.get_shell_pid(terminal_id)
    }

    /// Get root PIDs for port detection.
    /// With session backends (dtach/tmux), the PTY child is the attach process,
    /// not the actual service. This method finds the real service root PID.
    pub fn get_service_pids(&self, terminal_id: &str) -> Vec<u32> {
        #[cfg(unix)]
        {
            match self.session_backend() {
                ResolvedBackend::Dtach => {
                    return self.get_dtach_service_pids(terminal_id);
                }
                ResolvedBackend::Tmux => {
                    return self.get_tmux_service_pids(terminal_id);
                }
                _ => {}
            }
        }
        self.get_shell_pid(terminal_id).into_iter().collect()
    }

    /// Find the dtach daemon PID holding the session socket, excluding the
    /// attach PID. Uses the /proc-based socket scan (no `lsof` subprocess on
    /// Linux — a per-poll `lsof -t` was ~1s each).
    #[cfg(unix)]
    fn get_dtach_service_pids(&self, terminal_id: &str) -> Vec<u32> {
        let session_backend = self.session_backend();
        let session_name = session_backend.session_name(terminal_id);
        let socket_path = match session_backend.socket_path(&session_name) {
            Some(p) if p.exists() => p,
            _ => return self.get_shell_pid(terminal_id).into_iter().collect(),
        };

        let holders = find_pids_for_unix_sockets(std::slice::from_ref(&socket_path));
        let attach_pid = self.get_shell_pid(terminal_id);
        let pids: Vec<u32> = holders
            .get(&socket_path)
            .into_iter()
            .flatten()
            .copied()
            .filter(|pid| Some(*pid) != attach_pid)
            .collect();

        if pids.is_empty() {
            self.get_shell_pid(terminal_id).into_iter().collect()
        } else {
            pids
        }
    }

    /// Find the shell PID inside a tmux session pane.
    #[cfg(unix)]
    fn get_tmux_service_pids(&self, terminal_id: &str) -> Vec<u32> {
        let session_name = self.session_backend().session_name(terminal_id);
        let output = match crate::process::safe_output(
            crate::session_backend::session_backend_command("tmux").args([
                "list-panes",
                "-t",
                &session_name,
                "-F",
                "#{pane_pid}",
            ]),
        ) {
            Ok(o) if o.status.success() => o,
            _ => return self.get_shell_pid(terminal_id).into_iter().collect(),
        };

        let stdout = String::from_utf8_lossy(&output.stdout);
        let pids: Vec<u32> = stdout
            .lines()
            .filter_map(|line| line.trim().parse::<u32>().ok())
            .collect();

        if pids.is_empty() {
            self.get_shell_pid(terminal_id).into_iter().collect()
        } else {
            pids
        }
    }

    /// Batch version of `get_service_pids` for multiple terminals at once.
    /// On Linux with dtach, reads `/proc` once instead of spawning `lsof` per
    /// terminal; with tmux, one `list-panes -a` covers every session.
    pub fn get_batch_service_pids(&self, terminal_ids: &[&str]) -> HashMap<String, Vec<u32>> {
        #[cfg(unix)]
        {
            match self.session_backend() {
                ResolvedBackend::Dtach => return self.get_batch_dtach_service_pids(terminal_ids),
                ResolvedBackend::Tmux => return self.get_batch_tmux_service_pids(terminal_ids),
                _ => {}
            }
        }
        // Fallback: call per-terminal method
        terminal_ids
            .iter()
            .map(|tid| (tid.to_string(), self.get_service_pids(tid)))
            .collect()
    }

    /// Batch tmux pane lookup: one `list-panes -a` for every session at once,
    /// instead of a `tmux` per terminal. The memory poll asks for every live
    /// terminal every few seconds, so per-terminal spawning is the difference
    /// between one subprocess a pass and one per open terminal.
    ///
    /// A session tmux does not report falls back to the PTY's own child, as the
    /// single-terminal path does.
    #[cfg(unix)]
    fn get_batch_tmux_service_pids(&self, terminal_ids: &[&str]) -> HashMap<String, Vec<u32>> {
        let panes = match crate::process::safe_output(
            crate::session_backend::session_backend_command("tmux").args([
                "list-panes",
                "-a",
                "-F",
                "#{session_name} #{pane_pid}",
            ]),
        ) {
            Ok(output) if output.status.success() => {
                parse_tmux_pane_pids(&String::from_utf8_lossy(&output.stdout))
            }
            _ => HashMap::new(),
        };

        let backend = self.session_backend();
        terminal_ids
            .iter()
            .map(|&tid| {
                let pids = match panes.get(&backend.session_name(tid)) {
                    Some(pids) if !pids.is_empty() => pids.clone(),
                    _ => self.get_shell_pid(tid).into_iter().collect(),
                };
                (tid.to_string(), pids)
            })
            .collect()
    }

    /// Batch dtach PID lookup. On Linux, reads `/proc/net/unix` + `/proc/*/fd/`
    /// once for all sockets. On other Unix, falls back to lsof per terminal.
    #[cfg(unix)]
    fn get_batch_dtach_service_pids(&self, terminal_ids: &[&str]) -> HashMap<String, Vec<u32>> {
        let session_backend = self.session_backend();
        // Collect socket paths for all terminals
        let mut socket_to_terminal: HashMap<std::path::PathBuf, &str> = HashMap::new();
        let mut attach_pids: HashMap<&str, Option<u32>> = HashMap::new();

        for &tid in terminal_ids {
            let session_name = session_backend.session_name(tid);
            if let Some(p) = session_backend.socket_path(&session_name)
                && p.exists()
            {
                socket_to_terminal.insert(p, tid);
                attach_pids.insert(tid, self.get_shell_pid(tid));
            }
        }

        // Resolve PIDs for all sockets at once
        let socket_pids =
            find_pids_for_unix_sockets(&socket_to_terminal.keys().cloned().collect::<Vec<_>>());

        // Build result map
        let mut result: HashMap<String, Vec<u32>> = HashMap::new();
        for &tid in attach_pids.keys() {
            let session_name = session_backend.session_name(tid);
            let socket_path = match session_backend.socket_path(&session_name) {
                Some(p) => p,
                None => {
                    result.insert(
                        tid.to_string(),
                        self.get_shell_pid(tid).into_iter().collect(),
                    );
                    continue;
                }
            };

            let attach_pid = attach_pids.get(tid).copied().flatten();
            let pids: Vec<u32> = socket_pids
                .get(&socket_path)
                .map(|pids| {
                    pids.iter()
                        .copied()
                        .filter(|pid| Some(*pid) != attach_pid)
                        .collect()
                })
                .unwrap_or_default();

            if pids.is_empty() {
                result.insert(
                    tid.to_string(),
                    self.get_shell_pid(tid).into_iter().collect(),
                );
            } else {
                result.insert(tid.to_string(), pids);
            }
        }

        // Terminals without a valid socket path
        for &tid in terminal_ids {
            result
                .entry(tid.to_string())
                .or_insert_with(|| self.get_shell_pid(tid).into_iter().collect());
        }

        result
    }

    /// Check if the session backend handles mouse events (tmux with mouse on)
    pub fn uses_mouse_backend(&self) -> bool {
        matches!(self.session_backend(), ResolvedBackend::Tmux)
    }

    /// Capture the terminal buffer to a file (only works with tmux backend)
    /// Returns the path to the captured file, or None if not using tmux
    pub fn capture_buffer(&self, terminal_id: &str) -> Option<std::path::PathBuf> {
        // Check for WSL tmux first (Windows only)
        #[cfg(windows)]
        {
            let terminals = self.terminals.lock();
            if let Some(handle) = terminals.get(terminal_id)
                && matches!(handle.wsl_backend, Some(ResolvedBackend::Tmux))
            {
                let session_name = ResolvedBackend::Tmux.session_name(terminal_id);
                let output_path = std::env::temp_dir().join(format!(
                    "terminal-{}.txt",
                    &terminal_id[..8.min(terminal_id.len())]
                ));
                let distro = handle.wsl_distro.clone();
                drop(terminals); // Release lock before subprocess call

                let mut cmd = crate::process::command("wsl.exe");
                if let Some(d) = &distro {
                    cmd.args(["-d", d]);
                }
                cmd.args([
                    "--",
                    "tmux",
                    "capture-pane",
                    "-t",
                    &session_name,
                    "-p",
                    "-S",
                    "-",
                ]);
                return match crate::process::safe_output(&mut cmd) {
                    Ok(output) if output.status.success() => {
                        match std::fs::write(&output_path, &output.stdout) {
                            Ok(_) => {
                                log::info!("Captured WSL terminal buffer to {:?}", output_path);
                                Some(output_path)
                            }
                            Err(e) => {
                                log::error!("Failed to write capture file: {}", e);
                                None
                            }
                        }
                    }
                    Ok(output) => {
                        log::error!(
                            "WSL tmux capture-pane failed: {}",
                            String::from_utf8_lossy(&output.stderr)
                        );
                        None
                    }
                    Err(e) => {
                        log::error!("Failed to run WSL tmux capture-pane: {}", e);
                        None
                    }
                };
            }
        }

        if !matches!(self.session_backend(), ResolvedBackend::Tmux) {
            log::warn!("Buffer capture only supported with tmux backend");
            return None;
        }

        let session_name = self.session_backend().session_name(terminal_id);
        let output_path = std::env::temp_dir().join(format!(
            "terminal-{}.txt",
            &terminal_id[..8.min(terminal_id.len())]
        ));

        // Use tmux capture-pane to get the entire scrollback buffer
        let result = crate::process::safe_output(
            crate::session_backend::session_backend_command("tmux").args([
                "capture-pane",
                "-t",
                &session_name,
                "-p", // output to stdout
                "-S",
                "-", // start from beginning of scrollback
            ]),
        );

        match result {
            Ok(output) if output.status.success() => {
                match std::fs::write(&output_path, &output.stdout) {
                    Ok(_) => {
                        log::info!("Captured terminal buffer to {:?}", output_path);
                        Some(output_path)
                    }
                    Err(e) => {
                        log::error!("Failed to write capture file: {}", e);
                        None
                    }
                }
            }
            Ok(output) => {
                log::error!(
                    "tmux capture-pane failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                None
            }
            Err(e) => {
                log::error!("Failed to run tmux capture-pane: {}", e);
                None
            }
        }
    }

    /// Check if buffer capture is supported (tmux backend)
    pub fn supports_buffer_capture(&self) -> bool {
        matches!(self.session_backend(), ResolvedBackend::Tmux)
    }

    /// Clean up a PtyHandle after the process exited naturally (reader got EOF).
    /// Removes the handle from the internal map and joins threads in the background.
    pub fn cleanup_exited(&self, terminal_id: &str, generation: PtyGeneration) -> bool {
        let mut instances = self.instances.lock();
        if !instances.claim_exit(terminal_id, generation) {
            return false;
        }
        let handle = {
            let mut terminals = self.terminals.lock();
            if terminals
                .get(terminal_id)
                .is_some_and(|handle| handle.generation == generation)
            {
                terminals.remove(terminal_id)
            } else {
                None
            }
        };
        #[cfg(windows)]
        if let Some(handle) = handle.as_ref() {
            instances.record_exited_wsl_metadata(
                terminal_id,
                generation,
                handle.wsl_distro.clone(),
                handle.wsl_backend,
            );
        }
        #[cfg(unix)]
        if let Some(handle) = handle.as_ref() {
            instances.record_exited_process_session(
                terminal_id,
                generation,
                handle.process_session,
            );
        }
        drop(instances);
        if let Some(handle) = handle {
            // Process already EOF'd — only reap the reader/writer threads. The later
            // `kill()` in the exit-events loop does the session kill (and finds the
            // handle already gone here).
            self.enqueue_teardown(TeardownJob {
                handle: Some(handle),
                kind: TeardownKind::ReapOnly,
                pending_session_kill: None,
            });
        }
        true
    }
}

impl crate::terminal::TerminalTransport for PtyManager {
    fn send_input(&self, terminal_id: &str, data: &[u8]) {
        self.send_input(terminal_id, data)
    }

    fn send_response(&self, terminal_id: &str, data: &[u8]) {
        self.write_response(terminal_id, data)
    }

    fn resize(&self, terminal_id: &str, cols: u16, rows: u16) {
        self.resize(terminal_id, cols, rows)
    }

    fn uses_mouse_backend(&self) -> bool {
        self.uses_mouse_backend()
    }

    /// The PTY owner is the headless daemon: no system clipboard to write to,
    /// no UI thread to answer a read request, and nothing that drains the
    /// queues. Dropping OSC 52 here is what keeps them from growing forever.
    /// The client mirroring this terminal still services them.
    fn handles_clipboard(&self) -> bool {
        false
    }

    fn load_terminal_modes(&self, terminal_id: &str) -> Option<crate::terminal::TerminalModeState> {
        #[cfg(unix)]
        if self.session_backend() == ResolvedBackend::Dtach {
            return crate::session_backend::load_dtach_mode_state(
                &ResolvedBackend::Dtach.session_name(terminal_id),
            );
        }
        #[cfg(not(unix))]
        let _ = terminal_id;
        None
    }

    fn persist_terminal_modes(&self, terminal_id: &str, modes: crate::terminal::TerminalModeState) {
        #[cfg(unix)]
        if self.session_backend() == ResolvedBackend::Dtach {
            crate::session_backend::persist_dtach_mode_state(
                &ResolvedBackend::Dtach.session_name(terminal_id),
                modes,
            );
        }
        #[cfg(not(unix))]
        let _ = (terminal_id, modes);
    }
}

impl Drop for PtyManager {
    fn drop(&mut self) {
        // On drop, just detach - don't kill sessions
        // This allows sessions to persist across app restarts
        self.detach_all();

        // Close the teardown channel so the worker threads drain any buffered jobs
        // and then exit on `Closed`. We intentionally do NOT join the workers here:
        // teardown can block on `lsof`/`tmux kill-session`/`waitpid`, and joining
        // would risk stalling app quit on a hung subprocess. This matches the prior
        // behavior of detached-per-call threads (also never joined). As a result,
        // teardown of already-enqueued jobs is best-effort at quit — the process may
        // exit before slow jobs finish, which is acceptable for graceful detach.
        drop(self.teardown_tx.take());
        drop(self.reaper_tx.take());
    }
}

#[cfg(windows)]
fn windows_exit_code(process: &std::os::windows::io::OwnedHandle) -> Option<u32> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};

    // SAFETY: the handle is owned by the caller, and the status pointer is
    // valid for a u32. A signaled handle disambiguates exit code STILL_ACTIVE.
    unsafe {
        if WaitForSingleObject(process.as_raw_handle(), 100) != WAIT_OBJECT_0 {
            return None;
        }
        let mut status = 0;
        (GetExitCodeProcess(process.as_raw_handle(), &mut status) != 0).then_some(status)
    }
}

/// Try to retrieve the exit code for a process that has exited.
/// Uses `waitpid` on Unix to get the actual exit status.
#[cfg(not(windows))]
fn wait_for_exit_code(pid: u32) -> Option<u32> {
    #[cfg(unix)]
    {
        // The process should have exited by now (reader got EOF).
        // Try a few times with small delays in case it hasn't fully terminated yet.
        for _ in 0..10 {
            let mut status: libc::c_int = 0;
            let result = unsafe { libc::waitpid(pid as i32, &mut status, libc::WNOHANG) };
            if result > 0 {
                if libc::WIFEXITED(status) {
                    return Some(libc::WEXITSTATUS(status) as u32);
                }
                // Killed by signal — no exit code
                return None;
            }
            if result < 0 {
                // ECHILD — already reaped by someone else
                return None;
            }
            // result == 0: not exited yet, wait briefly
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        None
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        None
    }
}

/// Parse `tmux list-panes -a -F '#{session_name} #{pane_pid}'` into the pane
/// pids of each session.
///
/// Split at the last space, not the first: okena's own session names have no
/// spaces, but a session a user made by hand can, and it is listed too.
#[cfg(unix)]
fn parse_tmux_pane_pids(stdout: &str) -> HashMap<String, Vec<u32>> {
    let mut panes: HashMap<String, Vec<u32>> = HashMap::new();
    for line in stdout.lines() {
        let Some((session, pid)) = line.trim().rsplit_once(' ') else {
            continue;
        };
        if let Ok(pid) = pid.trim().parse::<u32>() {
            panes
                .entry(session.trim().to_string())
                .or_default()
                .push(pid);
        }
    }
    panes
}

/// Find which PIDs have the given Unix sockets open.
///
/// On Linux, reads `/proc/net/unix` to map socket paths to inode numbers,
/// then scans `/proc/*/fd/` to find PIDs holding those inodes.
/// On macOS, uses `libproc` to scan each process's socket fds — no subprocess.
/// On other Unix systems, falls back to a single `lsof` invocation.
#[cfg(unix)]
pub(crate) fn find_pids_for_unix_sockets(
    socket_paths: &[std::path::PathBuf],
) -> HashMap<std::path::PathBuf, Vec<u32>> {
    if socket_paths.is_empty() {
        return HashMap::new();
    }

    #[cfg(target_os = "linux")]
    {
        find_pids_for_unix_sockets_linux(socket_paths)
    }

    #[cfg(target_os = "macos")]
    {
        crate::macos_proc::pids_holding_unix_sockets(socket_paths)
    }

    #[cfg(all(unix, not(target_os = "linux"), not(target_os = "macos")))]
    {
        find_pids_for_unix_sockets_lsof(socket_paths)
    }
}

/// Linux implementation: read `/proc/net/unix` and `/proc/*/fd/` — no subprocess spawning.
#[cfg(target_os = "linux")]
fn find_pids_for_unix_sockets_linux(
    socket_paths: &[std::path::PathBuf],
) -> HashMap<std::path::PathBuf, Vec<u32>> {
    // Step 1: Read /proc/net/unix to find inodes for our socket paths.
    // Format: "Num RefCount Protocol Flags Type St Inode Path"
    let proc_net = match std::fs::read_to_string("/proc/net/unix") {
        Ok(s) => s,
        Err(_) => return HashMap::new(),
    };

    // Build a set of canonical socket paths for fast lookup
    let canonical_paths: HashMap<std::path::PathBuf, &std::path::PathBuf> = socket_paths
        .iter()
        .filter_map(|p| std::fs::canonicalize(p).ok().map(|c| (c, p)))
        .collect();

    // Map inode -> original socket path
    let mut inode_to_path: HashMap<u64, &std::path::PathBuf> = HashMap::new();
    for line in proc_net.lines().skip(1) {
        // Fields are space-separated; path is the last field (may be absent)
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 8 {
            continue;
        }
        let inode: u64 = match fields[6].parse() {
            Ok(i) => i,
            Err(_) => continue,
        };
        let path_str = fields[7];
        let path = std::path::Path::new(path_str);

        // Check against canonical paths
        if let Some(&orig) = canonical_paths.get(path) {
            inode_to_path.insert(inode, orig);
        } else if let Ok(canon) = std::fs::canonicalize(path)
            && let Some(&orig) = canonical_paths.get(&canon)
        {
            inode_to_path.insert(inode, orig);
        }
    }

    if inode_to_path.is_empty() {
        return HashMap::new();
    }

    // Step 2: Scan /proc/*/fd/ to find PIDs that hold these inodes.
    let mut result: HashMap<std::path::PathBuf, Vec<u32>> = HashMap::new();

    let proc_dir = match std::fs::read_dir("/proc") {
        Ok(d) => d,
        Err(_) => return HashMap::new(),
    };

    for entry in proc_dir.flatten() {
        let pid: u32 = match entry.file_name().to_str().and_then(|s| s.parse().ok()) {
            Some(p) => p,
            None => continue,
        };

        let fd_dir = entry.path().join("fd");
        let fd_entries = match std::fs::read_dir(&fd_dir) {
            Ok(d) => d,
            Err(_) => continue, // permission denied or process gone
        };

        for fd_entry in fd_entries.flatten() {
            // readlink on /proc/<pid>/fd/<n> gives "socket:[<inode>]"
            let link = match std::fs::read_link(fd_entry.path()) {
                Ok(l) => l,
                Err(_) => continue,
            };
            let link_str = match link.to_str() {
                Some(s) => s,
                None => continue,
            };
            // Parse "socket:[12345]"
            if let Some(inode_str) = link_str
                .strip_prefix("socket:[")
                .and_then(|s| s.strip_suffix(']'))
                && let Ok(inode) = inode_str.parse::<u64>()
                && let Some(&socket_path) = inode_to_path.get(&inode)
            {
                result.entry(socket_path.clone()).or_default().push(pid);
            }
            // Early exit if we found all inodes
            // (not worth the bookkeeping for a small set)
        }
    }

    result
}

/// Fallback for non-Linux, non-macOS Unix (e.g. BSD): single `lsof` call for
/// all sockets. macOS uses `crate::macos_proc` instead.
#[cfg(all(unix, not(target_os = "linux"), not(target_os = "macos")))]
fn find_pids_for_unix_sockets_lsof(
    socket_paths: &[std::path::PathBuf],
) -> HashMap<std::path::PathBuf, Vec<u32>> {
    // lsof can take multiple file arguments at once
    let mut cmd = crate::process::command("lsof");
    cmd.arg("-t");
    for path in socket_paths {
        cmd.arg(path);
    }

    let output = match crate::process::safe_output(&mut cmd) {
        Ok(o) if o.status.success() => o,
        _ => return HashMap::new(),
    };

    // lsof -t with multiple files just lists PIDs (no file association).
    // We need per-file results, so use full output instead.
    drop(output);

    let mut cmd = crate::process::command("lsof");
    cmd.arg("-F").arg("pn"); // machine-readable: p=PID, n=name fields
    for path in socket_paths {
        cmd.arg(path);
    }

    let output = match crate::process::safe_output(&mut cmd) {
        Ok(o) if o.status.success() => o,
        _ => return HashMap::new(),
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut result: HashMap<std::path::PathBuf, Vec<u32>> = HashMap::new();
    let mut current_pid: Option<u32> = None;

    // lsof -F output: lines starting with 'p' = PID, 'n' = name (path)
    for line in stdout.lines() {
        if let Some(pid_str) = line.strip_prefix('p') {
            current_pid = pid_str.parse().ok();
        } else if let Some(name) = line.strip_prefix('n')
            && let Some(pid) = current_pid
        {
            let path = std::path::PathBuf::from(name);
            if socket_paths.contains(&path) {
                result.entry(path).or_default().push(pid);
            }
        }
    }

    result
}

/// Return the first direct child pid of `pid` (oldest first, see `linux_children`).
/// Used to walk from a dtach daemon down to the actual shell process.
#[cfg(target_os = "linux")]
fn first_proc_child(pid: u32) -> Option<u32> {
    crate::terminal::linux_children(pid)?.into_iter().next()
}

#[cfg(target_os = "macos")]
fn first_proc_child(pid: u32) -> Option<u32> {
    crate::macos_proc::first_child_pid(pid)
}

#[cfg(all(unix, not(target_os = "linux"), not(target_os = "macos")))]
fn first_proc_child(pid: u32) -> Option<u32> {
    let output = crate::process::safe_output(
        crate::process::command("pgrep").args(["-P", &pid.to_string()]),
    )
    .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .and_then(|s| s.trim().parse().ok())
}

/// The environment a terminal launches with.
///
/// `OKENA_TERMINAL_ID` belongs here, with everything else that has to reach
/// the process, and not only on the outer command. A session backend such as
/// tmux starts the shell from its *server's* environment, not from the client
/// that asked: the terminal id set on `tmux new-session` itself was dropped,
/// and every session inherited whichever id the tmux server had been started
/// with. Every agent's MCP server then resolved to that one terminal's project
/// — reporting status against it, and refusing to start sub-agents because it
/// was not linked to a task. Values in this list are forwarded with `-e`,
/// which is the only way through.
///
/// Last, so no inherited or configured value can shadow it.
pub(crate) fn terminal_launch_environment(
    extra: &[(String, Option<String>)],
    plan: &[(String, String)],
    terminal_id: &str,
) -> Vec<(String, Option<String>)> {
    let mut environment = extra.to_vec();
    for (key, value) in plan {
        environment.retain(|(existing, _)| existing != key);
        environment.push((key.clone(), Some(value.clone())));
    }
    environment.retain(|(existing, _)| existing != "OKENA_TERMINAL_ID");
    environment.push((
        "OKENA_TERMINAL_ID".to_string(),
        Some(terminal_id.to_string()),
    ));
    environment
}

/// Resolve the slave device path for a pty master.
///
/// Uses portable-pty's cached name (resolved once via the reentrant
/// `ttyname_r` at `openpty`) rather than `libc::ptsname`, which returns a
/// pointer into a single static buffer — terminals are created without holding
/// the `instances` lock, so two concurrent creations could read each other's
/// path and hand a pane the wrong `$OKENA_TTY`.
#[cfg(unix)]
fn slave_pty_path(master: &dyn MasterPty) -> Option<String> {
    Some(master.tty_name()?.to_string_lossy().into_owned())
}

/// Variables terminal emulators export to identify themselves. Okena inherits
/// them from whatever terminal launched it, and a pane that keeps them is
/// detected as that terminal: Claude Code skips OSC 52 under VTE.
const PARENT_TERMINAL_VARS: &[&str] = &[
    "VTE_VERSION",
    "GNOME_TERMINAL_SCREEN",
    "GNOME_TERMINAL_SERVICE",
    "KONSOLE_VERSION",
    "KONSOLE_DBUS_SERVICE",
    "KONSOLE_DBUS_SESSION",
    "KONSOLE_DBUS_WINDOW",
    "XTERM_VERSION",
    "XTERM_SHELL",
    "XTERM_LOCALE",
    "TILIX_ID",
    "TERMINATOR_UUID",
    "TERMINATOR_DBUS_NAME",
    "TERMINATOR_DBUS_PATH",
    "KITTY_WINDOW_ID",
    "KITTY_PID",
    "KITTY_PUBLIC_KEY",
    "KITTY_LISTEN_ON",
    "ALACRITTY_WINDOW_ID",
    "ALACRITTY_LOG",
    "ALACRITTY_SOCKET",
    "WEZTERM_PANE",
    "WEZTERM_UNIX_SOCKET",
    "WEZTERM_EXECUTABLE",
    "WEZTERM_EXECUTABLE_DIR",
    "GHOSTTY_RESOURCES_DIR",
    "GHOSTTY_BIN_DIR",
    "ITERM_SESSION_ID",
    "ITERM_PROFILE",
    "LC_TERMINAL",
    "LC_TERMINAL_VERSION",
    "TERM_SESSION_ID",
    "TERM_PROGRAM_VERSION",
    "TERMINAL_EMULATOR",
    "WT_SESSION",
    "WT_PROFILE_ID",
    "COLORFGBG",
];

/// Pane environment that replaces the parent terminal's identity with
/// Okena's: removes each inherited [`PARENT_TERMINAL_VARS`] entry and agent
/// session variable ([`okena_core::process::AGENT_SESSION_VARS`]: a daemon
/// started from inside an agent would mark every pane as that agent's child)
/// that `is_inherited` reports, and names Okena as `TERM_PROGRAM`.
fn parent_terminal_environment(
    is_inherited: impl Fn(&str) -> bool,
) -> Vec<(String, Option<String>)> {
    let mut environment: Vec<(String, Option<String>)> = PARENT_TERMINAL_VARS
        .iter()
        .chain(okena_core::process::AGENT_SESSION_VARS)
        .filter(|name| is_inherited(name))
        .map(|name| (name.to_string(), None))
        .collect();
    environment.push(("TERM_PROGRAM".to_string(), Some("okena".to_string())));
    environment
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// The pane pid is the shell tmux runs, which lives under the tmux server
    /// and not under the attach process okena holds — so the memory poll only
    /// ever reaches an agent's real processes through this output.
    #[cfg(unix)]
    #[test]
    fn tmux_panes_are_read_per_session() {
        let panes = parse_tmux_pane_pids(
            "tm-1850944c 44261\ntm-1850944c 44263\ntm-abcdef01 500\n\nrubbish\n",
        );
        assert_eq!(panes["tm-1850944c"], vec![44261, 44263], "every pane counts");
        assert_eq!(panes["tm-abcdef01"], vec![500]);
        assert_eq!(panes.len(), 2, "a line with no pid is skipped: {panes:?}");
    }

    /// A hand-made session sits in the same listing; its name must not be
    /// truncated at the first space into a name no lookup matches.
    #[cfg(unix)]
    #[test]
    fn a_session_name_with_a_space_keeps_it() {
        let panes = parse_tmux_pane_pids("my session 77\n");
        assert_eq!(panes["my session"], vec![77]);
    }

    #[test]
    fn a_terminal_launches_knowing_its_own_id() {
        let env = terminal_launch_environment(&[], &[], "t-1");
        assert!(
            env.contains(&("OKENA_TERMINAL_ID".to_string(), Some("t-1".to_string()))),
            "{env:?}"
        );
    }

    #[test]
    fn no_other_value_can_shadow_the_terminal_id() {
        // A stale id from the process that started okena, or one a launch
        // plan happened to carry, must lose to the terminal's own.
        let env = terminal_launch_environment(
            &[("OKENA_TERMINAL_ID".to_string(), Some("stale".to_string()))],
            &[("OKENA_TERMINAL_ID".to_string(), "plan".to_string())],
            "t-1",
        );
        let ids: Vec<_> = env
            .iter()
            .filter(|(k, _)| k == "OKENA_TERMINAL_ID")
            .collect();
        assert_eq!(ids.len(), 1, "{env:?}");
        assert_eq!(ids[0].1.as_deref(), Some("t-1"));
    }

    #[test]
    fn a_tmux_session_is_handed_the_terminal_id_explicitly() {
        // tmux starts the shell from its server's environment, so the id only
        // arrives if it is passed with `-e`.
        let env = terminal_launch_environment(&[], &[], "t-42");
        let (_, args) = crate::session_backend::ResolvedBackend::Tmux
            .build_command("tm-t42", "/home/user", None, &env)
            .expect("tmux command");
        assert!(
            args[1].contains("-e 'OKENA_TERMINAL_ID=t-42'"),
            "{}",
            args[1]
        );
    }

    #[test]
    fn generation_rejects_delayed_and_duplicate_exits() {
        let mut instances = PtyInstances::default();
        let old = PtyGeneration(1);
        let current = PtyGeneration(2);

        instances.publish("t1", old);
        instances.publish("t1", current);

        assert!(!instances.claim_exit("t1", old));
        assert!(instances.is_current("t1", current));
        assert!(instances.claim_exit("t1", current));
        assert!(!instances.claim_exit("t1", current));
    }

    #[cfg(windows)]
    #[test]
    fn conpty_drains_output_before_reporting_the_child_exit_code() {
        let (manager, events) = PtyManager::new(SessionBackend::None);
        let shell = ShellType::Custom {
            path: "cmd.exe".into(),
            args: vec![
                "/D".into(),
                "/C".into(),
                "echo final-output & exit /b 7".into(),
            ],
        };
        let cwd = std::env::temp_dir();
        let id = manager
            .create_terminal_with_shell(cwd.to_str().unwrap(), Some(&shell))
            .expect("create ConPTY");

        // Feed ConPTY's startup queries through the same emulator used by the daemon.
        let manager = Arc::new(manager);
        let terminal = crate::terminal::Terminal::new(
            id.clone(),
            Default::default(),
            manager.clone(),
            cwd.to_string_lossy().into_owned(),
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut output = Vec::new();
        loop {
            assert!(
                std::time::Instant::now() < deadline,
                "ConPTY stays open after child exit"
            );
            match events.try_recv() {
                Ok(PtyEvent::Data { data, .. }) => {
                    terminal.process_output(&data);
                    output.extend(data);
                }
                Ok(PtyEvent::Exit {
                    terminal_id,
                    generation,
                    exit_code,
                }) => {
                    assert_eq!(terminal_id, id);
                    assert_eq!(exit_code, Some(7));
                    assert!(String::from_utf8_lossy(&output).contains("final-output"));
                    assert!(manager.cleanup_exited(&id, generation));
                    break;
                }
                Err(async_channel::TryRecvError::Empty) => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(error) => panic!("ConPTY event channel closed: {error}"),
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn conpty_input_closure_after_child_exit_does_not_interrupt_the_reader() {
        struct ClosedInput;

        impl Write for ClosedInput {
            fn write(&mut self, _bytes: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        for child_exited in [false, true] {
            let terminal_id = String::from("conpty");
            let shutdown = Arc::new(PtyShutdownState::new(terminal_id.clone(), PtyGeneration(1)));
            shutdown.child_exited.store(child_exited, Ordering::Release);
            let queue = Arc::new(PtyWriteQueue::new());
            assert_eq!(queue.push_input(b"pending input"), Queued::Ok);
            let (tx, events) = async_channel::bounded(1);
            let writer: Box<dyn Write + Send> = Box::new(ClosedInput);
            PtyManager::write_loop(
                Arc::new(Mutex::new(writer)),
                queue,
                shutdown.clone(),
                tx,
                terminal_id,
            );

            assert_eq!(shutdown.is_broken(), !child_exited);
            if child_exited {
                assert!(
                    events.try_recv().is_err(),
                    "only the reader reports natural exit"
                );
            } else {
                assert!(matches!(
                    events.try_recv(),
                    Ok(PtyEvent::Exit {
                        exit_code: None,
                        ..
                    })
                ));
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn exited_generation_retains_wsl_teardown_target() {
        let mut instances = PtyInstances::default();
        let generation = PtyGeneration(1);
        instances.publish("wsl-terminal", generation);
        assert!(instances.claim_exit("wsl-terminal", generation));

        instances.record_exited_wsl_metadata(
            "wsl-terminal",
            generation,
            Some("Ubuntu".to_string()),
            Some(ResolvedBackend::Dtach),
        );
        let exited = instances
            .claim_exited("wsl-terminal", generation)
            .expect("exited generation");

        assert_eq!(exited.wsl_distro.as_deref(), Some("Ubuntu"));
        assert_eq!(exited.wsl_backend, Some(ResolvedBackend::Dtach));
        assert_eq!(
            PtyManager::wsl_teardown_target(None, Some(&exited)),
            (Some("Ubuntu".to_string()), Some(ResolvedBackend::Dtach))
        );
    }

    #[test]
    fn launch_environment_gets_the_plan_project_and_yields_to_plan_variables() {
        let (manager, _events) = PtyManager::new(SessionBackend::None);
        manager.set_launch_environment(Arc::new(|project| {
            vec![
                ("PROJECT".to_string(), project.map(str::to_owned)),
                ("SHARED".to_string(), Some("launch".to_string())),
            ]
        }));
        let plan = TerminalLaunchPlan::for_shell(ShellType::Default)
            .with_environment(vec![("SHARED".to_string(), "plan".to_string())])
            .for_project("main");
        assert_eq!(
            manager.launch_environment(&plan, "t-1"),
            [
                ("PROJECT".to_string(), Some("main".to_string())),
                ("SHARED".to_string(), Some("plan".to_string())),
                ("OKENA_TERMINAL_ID".to_string(), Some("t-1".to_string())),
            ]
        );
        let plain = TerminalLaunchPlan::for_shell(ShellType::Default);
        assert_eq!(
            manager.launch_environment(&plain, "t-1")[0],
            ("PROJECT".to_string(), None)
        );
    }

    /// Runs on a machine without a systemd user manager too: there the pane
    /// must start unconfined rather than fail.
    #[test]
    #[cfg(target_os = "linux")]
    fn pane_runs_in_its_own_memory_scope_and_keeps_its_environment() {
        let fixture = std::env::temp_dir().join(format!(
            "okena-pty-scope-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&fixture).expect("create fixture");
        let out = fixture.join("report");
        let limits = crate::pane_scope::PaneMemoryLimits {
            enabled: true,
            memory_high: "1G".parse().expect("limit"),
            memory_max: "2G".parse().expect("limit"),
            memory_swap_max: "512M".parse().expect("limit"),
        };
        let (manager, _events) = PtyManager::new(SessionBackend::None);
        manager.set_pane_memory_limits(limits.clone());
        manager.set_launch_environment(Arc::new(|_| {
            vec![("OKENA_SCOPE_MARKER".to_string(), Some("kept".to_string()))]
        }));
        // `$$` and `${…}` are canaries: systemd-run must not expand them.
        // The pane stays alive so the test can look its cgroup up from outside.
        let plan = TerminalLaunchPlan {
            route: ShellType::Default,
            initial_command: Some(crate::backend::TerminalLaunchCommand {
                program: "/bin/sh".to_string(),
                args: vec![
                    "-c".to_string(),
                    "cg=$(sed -n 's/^0:://p' /proc/self/cgroup); \
                     { echo \"$OKENA_SCOPE_MARKER\"; echo $$; echo \"${OKENA_SCOPE_MARKER#k}\"; \
                       cat \"/sys/fs/cgroup$cg/memory.high\" \"/sys/fs/cgroup$cg/memory.max\" \"/sys/fs/cgroup$cg/memory.swap.max\" 2>/dev/null; \
                     } > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; exec sleep 30"
                        .to_string(),
                    "okena-test".to_string(),
                    out.to_string_lossy().into_owned(),
                ],
            }),
            ..TerminalLaunchPlan::for_shell(ShellType::Default)
        };
        let cwd = fixture.to_string_lossy().into_owned();
        let terminal_id = manager
            .create_terminal_with_plan(&cwd, &plan)
            .expect("create PTY");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !out.exists() {
            assert!(std::time::Instant::now() < deadline, "pane wrote nothing");
            std::thread::sleep(Duration::from_millis(10));
        }
        let report = std::fs::read_to_string(&out).expect("read report");
        let lines: Vec<&str> = report.lines().collect();
        let cgroup = lines
            .get(1)
            .and_then(|pid| std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok())
            .unwrap_or_default();
        manager.kill(&terminal_id);
        assert_eq!(
            manager.flush_teardown_with_timeout(Duration::from_secs(5), &[]),
            Ok(())
        );
        let _ = std::fs::remove_dir_all(&fixture);

        assert_eq!(lines.first(), Some(&"kept"), "report: {report:?}");
        assert_eq!(lines.get(2), Some(&"ept"), "report: {report:?}");
        let scoped = crate::pane_scope::scope_command_prefix(&limits, &terminal_id).is_some();
        assert_eq!(
            cgroup.contains(crate::pane_scope::PANE_SCOPE_PREFIX),
            scoped,
            "cgroup: {cgroup:?}, report: {report:?}"
        );
        if scoped {
            assert_eq!(
                lines[3..],
                [
                    (1u64 << 30).to_string(),
                    (2u64 << 30).to_string(),
                    (512u64 << 20).to_string()
                ],
                "report: {report:?}"
            );
        }
    }

    #[test]
    fn parent_terminal_identity_is_removed_and_okena_named() {
        // A pane keeps the user's Claude Code configuration, only the
        // launching agent's session identity goes.
        let environment = parent_terminal_environment(|name| {
            matches!(
                name,
                "VTE_VERSION"
                    | "WT_SESSION"
                    | "CLAUDECODE"
                    | "CLAUDE_CODE_ENTRYPOINT"
                    | "CLAUDE_CODE_USE_BEDROCK"
            )
        });
        assert_eq!(
            environment,
            [
                ("VTE_VERSION".to_string(), None),
                ("WT_SESSION".to_string(), None),
                ("CLAUDECODE".to_string(), None),
                ("CLAUDE_CODE_ENTRYPOINT".to_string(), None),
                ("TERM_PROGRAM".to_string(), Some("okena".to_string())),
            ]
        );
    }

    #[test]
    #[cfg(unix)]
    fn pane_names_okena_unless_the_launch_environment_overrides_it() {
        let fixture = std::env::temp_dir().join(format!(
            "okena-pty-term-program-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&fixture).expect("create fixture");
        let read_term_program = |manager: &PtyManager, name: &str| {
            let out = fixture.join(name);
            let plan = TerminalLaunchPlan {
                route: ShellType::Default,
                initial_command: Some(crate::backend::TerminalLaunchCommand {
                    program: "/bin/sh".to_string(),
                    args: vec![
                        "-c".to_string(),
                        "printf %s \"${TERM_PROGRAM-unset}\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\""
                            .to_string(),
                        "okena-test".to_string(),
                        out.to_string_lossy().into_owned(),
                    ],
                }),
                ..TerminalLaunchPlan::for_shell(ShellType::Default)
            };
            let cwd = fixture.to_string_lossy().into_owned();
            let terminal_id = manager
                .create_terminal_with_plan(&cwd, &plan)
                .expect("create PTY");
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !out.exists() {
                assert!(std::time::Instant::now() < deadline, "pane wrote nothing");
                std::thread::sleep(Duration::from_millis(10));
            }
            manager.kill(&terminal_id);
            std::fs::read_to_string(&out).expect("read TERM_PROGRAM")
        };

        let (manager, _events) = PtyManager::new(SessionBackend::None);
        assert_eq!(read_term_program(&manager, "default"), "okena");

        manager.set_launch_environment(Arc::new(|_| {
            vec![("TERM_PROGRAM".to_string(), Some("profile".to_string()))]
        }));
        assert_eq!(read_term_program(&manager, "override"), "profile");

        manager.flush_teardown();
        let _ = std::fs::remove_dir_all(&fixture);
    }

    #[test]
    fn reconnect_replaces_old_exit_claim_before_session_kill() {
        let (manager, _events) = PtyManager::new(SessionBackend::None);
        let cwd = std::env::temp_dir().to_string_lossy().into_owned();
        let terminal_id = manager
            .create_or_reconnect_terminal(Some("generation-reconnect"), &cwd)
            .expect("create old generation");
        let old_generation = manager
            .current_generation(&terminal_id)
            .expect("old generation");

        assert!(manager.cleanup_exited(&terminal_id, old_generation));
        manager
            .create_or_reconnect_terminal(Some(&terminal_id), &cwd)
            .expect("reserve new generation");
        let new_generation = manager
            .current_generation(&terminal_id)
            .expect("new generation");

        assert_ne!(old_generation, new_generation);
        assert!(!manager.kill_exited(&terminal_id, old_generation));
        assert!(manager.is_current_generation(&terminal_id, new_generation));
        manager.kill(&terminal_id);
        manager.flush_teardown();
    }

    #[test]
    #[cfg(unix)]
    fn immediate_exit_is_observed_after_handle_publication() {
        let (manager, events) = PtyManager::new(SessionBackend::None);
        let cwd = std::env::temp_dir().to_string_lossy().into_owned();
        let shell = ShellType::Custom {
            path: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), "exit 0".to_string()],
        };
        let terminal_id = manager
            .create_terminal_with_shell(&cwd, Some(&shell))
            .expect("create immediate-exit PTY");

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let generation = loop {
            match events.try_recv() {
                Ok(PtyEvent::Exit {
                    terminal_id: exited_id,
                    generation,
                    ..
                }) if exited_id == terminal_id => break generation,
                Ok(_) | Err(async_channel::TryRecvError::Empty)
                    if std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(_) | Err(async_channel::TryRecvError::Empty) => {
                    panic!("immediate process did not emit Exit")
                }
                Err(async_channel::TryRecvError::Closed) => panic!("PTY event channel closed"),
            }
        };

        assert!(manager.cleanup_exited(&terminal_id, generation));
        assert!(!manager.terminals.lock().contains_key(&terminal_id));
        manager.flush_teardown();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn direct_pty_kill_terminates_descendants_before_teardown_finishes() {
        let (manager, _events) = PtyManager::new(SessionBackend::None);
        let fixture = std::env::temp_dir().join(format!(
            "okena-pty-descendants-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&fixture).expect("create descendant fixture");
        let child_pid_file = fixture.join("child.pid");
        let plan = TerminalLaunchPlan {
            route: ShellType::Default,
            initial_command: Some(crate::backend::TerminalLaunchCommand {
                program: "/bin/sh".to_string(),
                args: vec![
                    "-c".to_string(),
                    // Publish only the complete PID; redirection creates an empty file first.
                    "sleep 30 & echo $! > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; wait".to_string(),
                    "okena-test".to_string(),
                    child_pid_file.to_string_lossy().into_owned(),
                ],
            }),
            environment: Vec::new(),
            project_id: None,
        };
        let terminal_id = manager
            .create_terminal_with_plan(&fixture.to_string_lossy(), &plan)
            .expect("create direct PTY");

        // The shell creates the file when it opens it for the redirect, before
        // `echo` writes the pid: wait for the pid itself, not the file.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let child_pid = loop {
            let pid = std::fs::read_to_string(&child_pid_file)
                .ok()
                .and_then(|pid| pid.trim().parse::<i32>().ok());
            match pid {
                Some(pid) => break pid,
                None if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                None => panic!("child pid was not written within 2s"),
            }
        };

        manager.kill(&terminal_id);
        assert_eq!(
            manager.flush_teardown_with_timeout(
                Duration::from_secs(2),
                std::slice::from_ref(&terminal_id)
            ),
            Ok(())
        );

        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while unsafe { libc::kill(child_pid, 0) == 0 } && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: the PID came from this test's child; signal 0 only checks liveness.
        let child_alive = unsafe { libc::kill(child_pid, 0) == 0 };
        if child_alive {
            // SAFETY: cleanup for the same test-owned child after a failed assertion.
            unsafe { libc::kill(child_pid, libc::SIGKILL) };
        }
        let _ = std::fs::remove_dir_all(&fixture);
        assert!(!child_alive, "direct PTY descendant survived teardown");
    }

    #[cfg(unix)]
    #[derive(Clone, Debug)]
    struct DelayedTerminationChild {
        release: Arc<(Mutex<bool>, Condvar)>,
        try_wait_error: bool,
    }

    #[cfg(unix)]
    impl portable_pty::ChildKiller for DelayedTerminationChild {
        fn kill(&mut self) -> std::io::Result<()> {
            Ok(())
        }

        fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
            Box::new(self.clone())
        }
    }

    #[cfg(unix)]
    impl Child for DelayedTerminationChild {
        fn try_wait(&mut self) -> std::io::Result<Option<portable_pty::ExitStatus>> {
            if self.try_wait_error {
                return Err(std::io::Error::other("indeterminate child status"));
            }
            let released = *self.release.0.lock();
            Ok(released.then(|| portable_pty::ExitStatus::with_exit_code(0)))
        }

        fn wait(&mut self) -> std::io::Result<portable_pty::ExitStatus> {
            let mut released = self.release.0.lock();
            while !*released {
                self.release.1.wait(&mut released);
            }
            Ok(portable_pty::ExitStatus::with_exit_code(0))
        }

        fn process_id(&self) -> Option<u32> {
            None
        }
    }

    #[cfg(unix)]
    #[test]
    fn shutdown_transfers_try_wait_errors_with_blocking_wait_to_reaper() {
        let child_release = Arc::new((Mutex::new(false), Condvar::new()));
        let reader_release = Arc::new((Mutex::new(false), Condvar::new()));
        let reader_wait = reader_release.clone();
        let (reader_started_tx, reader_started_rx) = mpsc::channel();
        let (reader_done_tx, reader_done_rx) = mpsc::channel();
        let reader_handle = std::thread::spawn(move || {
            reader_started_tx.send(()).expect("reader starts");
            let mut released = reader_wait.0.lock();
            while !*released {
                reader_wait.1.wait(&mut released);
            }
            reader_done_tx.send(()).expect("reader finishes");
        });
        reader_started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("reader waits before teardown");
        let handle = PtyHandle {
            generation: PtyGeneration(1),
            master: None,
            child: Box::new(DelayedTerminationChild {
                release: child_release.clone(),
                try_wait_error: true,
            }),
            process_session: None,
            write_queue: Arc::new(PtyWriteQueue::new()),
            writer: None,
            reader_handle: Some(reader_handle),
            writer_handle: None,
            shutdown: Arc::new(PtyShutdownState::new(
                "non-terminating".to_string(),
                PtyGeneration(1),
            )),
        };
        let (manager, _events) = PtyManager::new(SessionBackend::None);
        let started = std::time::Instant::now();
        PtyManager::shutdown_handle(
            handle,
            Some(&manager.teardown_tracker),
            manager.reaper_tx.as_ref(),
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "PTY teardown must not wait forever for child or reader"
        );
        assert!(
            reader_done_rx.try_recv().is_err(),
            "reader is still owned by the manager reaper until child/reader release"
        );
        *child_release.0.lock() = true;
        child_release.1.notify_all();
        *reader_release.0.lock() = true;
        reader_release.1.notify_all();
        reader_done_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("manager reaper joins released reader");
        assert_eq!(
            manager.flush_teardown_with_timeout(Duration::from_secs(1), &[]),
            Ok(())
        );
    }

    /// A child that stopped draining its PTY blocks the writer thread inside
    /// `write_all`. The reply path runs on the daemon's reactor, so it must
    /// queue and return instead of waiting behind that write.
    #[cfg(unix)]
    #[test]
    fn a_reply_does_not_wait_for_a_pty_write_the_child_is_not_draining() {
        struct BlockingWriter {
            entered: mpsc::Sender<()>,
            release: Arc<(Mutex<bool>, Condvar)>,
            written: mpsc::Sender<Vec<u8>>,
        }

        impl Write for BlockingWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                let _ = self.entered.send(());
                let mut released = self.release.0.lock();
                while !*released {
                    self.release.1.wait(&mut released);
                }
                let _ = self.written.send(buf.to_vec());
                Ok(buf.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let (manager, _events) = PtyManager::new(SessionBackend::None);
        let terminal_id = "reply-under-backpressure".to_string();
        let generation = PtyGeneration(1);
        let queue = Arc::new(PtyWriteQueue::new());
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let (entered_tx, entered_rx) = mpsc::channel();
        let (written_tx, written_rx) = mpsc::channel();
        let writer: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(Box::new(BlockingWriter {
                entered: entered_tx,
                release: Arc::clone(&release),
                written: written_tx,
            })));
        let shutdown = Arc::new(PtyShutdownState::new(terminal_id.clone(), generation));
        let (event_tx, _event_rx) = async_channel::unbounded();
        let writer_handle = std::thread::spawn({
            let writer = Arc::clone(&writer);
            let queue = Arc::clone(&queue);
            let shutdown = Arc::clone(&shutdown);
            let terminal_id = terminal_id.clone();
            move || PtyManager::write_loop(writer, queue, shutdown, event_tx, terminal_id)
        });
        manager.terminals.lock().insert(
            terminal_id.clone(),
            PtyHandle {
                generation,
                master: None,
                child: Box::new(DelayedTerminationChild {
                    release: Arc::new((Mutex::new(true), Condvar::new())),
                    try_wait_error: false,
                }),
                process_session: None,
                write_queue: Arc::clone(&queue),
                writer: Some(writer),
                reader_handle: None,
                writer_handle: Some(writer_handle),
                shutdown,
            },
        );

        manager.send_input(&terminal_id, b"a paste the child never reads");
        entered_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("writer thread is inside the PTY write");

        let (replied_tx, replied_rx) = mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                manager.write_response(&terminal_id, b"\x1b[0n");
                let _ = replied_tx.send(());
            });
            let replied = replied_rx.recv_timeout(Duration::from_secs(1));
            *release.0.lock() = true;
            release.1.notify_all();
            assert!(
                replied.is_ok(),
                "a reply must not wait on a PTY write the child is not draining"
            );
        });

        assert_eq!(
            written_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("the paste is written"),
            b"a paste the child never reads"
        );
        assert_eq!(
            written_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("the reply follows once the PTY drains"),
            b"\x1b[0n"
        );

        manager.terminals.lock().remove(&terminal_id);
    }

    #[cfg(unix)]
    #[test]
    fn shutdown_drops_manager_writer_clone_before_waiting_for_reader_eof() {
        struct DropNotifyingWriter(Option<mpsc::Sender<()>>);

        impl Write for DropNotifyingWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                Ok(buf.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        impl Drop for DropNotifyingWriter {
            fn drop(&mut self) {
                if let Some(sender) = self.0.take() {
                    let _ = sender.send(());
                }
            }
        }

        let child_release = Arc::new((Mutex::new(true), Condvar::new()));
        let (writer_dropped_tx, writer_dropped_rx) = mpsc::channel();
        let (reader_done_tx, reader_done_rx) = mpsc::channel();
        let reader_handle = std::thread::spawn(move || {
            writer_dropped_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("manager writer clone is dropped before reader join");
            reader_done_tx.send(()).expect("reader reaches EOF");
        });
        let handle = PtyHandle {
            generation: PtyGeneration(1),
            master: None,
            child: Box::new(DelayedTerminationChild {
                release: child_release,
                try_wait_error: false,
            }),
            process_session: None,
            write_queue: Arc::new(PtyWriteQueue::new()),
            writer: Some(Arc::new(Mutex::new(Box::new(DropNotifyingWriter(Some(
                writer_dropped_tx,
            )))))),
            reader_handle: Some(reader_handle),
            writer_handle: None,
            shutdown: Arc::new(PtyShutdownState::new(
                "writer-clone".to_string(),
                PtyGeneration(1),
            )),
        };

        PtyManager::shutdown_handle(handle, None, None);
        reader_done_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("reader joins after observing writer clone closure");
    }

    #[cfg(unix)]
    #[test]
    fn stuck_children_use_fixed_reaper_pool_and_keep_flush_pending() {
        const STUCK_CHILDREN: usize = REAPER_WORKERS + 5;
        let (manager, _events) = PtyManager::new(SessionBackend::None);
        let worker_deadline = std::time::Instant::now() + Duration::from_secs(1);
        while manager.reaper_worker_count.load(Ordering::Acquire) != REAPER_WORKERS {
            assert!(
                std::time::Instant::now() < worker_deadline,
                "fixed reaper workers did not start"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        let child_release = Arc::new((Mutex::new(false), Condvar::new()));
        let reader_release = Arc::new((Mutex::new(false), Condvar::new()));
        let (reader_done_tx, reader_done_rx) = mpsc::channel();
        for index in 0..STUCK_CHILDREN {
            let reader_wait = Arc::clone(&reader_release);
            let reader_done_tx = reader_done_tx.clone();
            let reader_handle = std::thread::spawn(move || {
                let mut released = reader_wait.0.lock();
                while !*released {
                    reader_wait.1.wait(&mut released);
                }
                reader_done_tx.send(index).expect("reader finishes");
            });
            let handle = PtyHandle {
                generation: PtyGeneration(index as u64 + 1),
                master: None,
                child: Box::new(DelayedTerminationChild {
                    release: Arc::clone(&child_release),
                    try_wait_error: false,
                }),
                process_session: None,
                write_queue: Arc::new(PtyWriteQueue::new()),
                writer: None,
                reader_handle: Some(reader_handle),
                writer_handle: None,
                shutdown: Arc::new(PtyShutdownState::new(
                    format!("stuck-{index}"),
                    PtyGeneration(index as u64 + 1),
                )),
            };
            PtyManager::shutdown_handle(
                handle,
                Some(&manager.teardown_tracker),
                manager.reaper_tx.as_ref(),
            );
        }

        assert_eq!(
            manager.reaper_worker_count.load(Ordering::Acquire),
            REAPER_WORKERS,
            "N stuck children must not create N reaper threads"
        );
        assert_eq!(*manager.teardown_tracker.pending.lock(), STUCK_CHILDREN);
        assert_eq!(
            manager.flush_teardown_with_timeout(Duration::from_millis(50), &[]),
            Err(TeardownIncomplete::TimedOut),
            "destructive flush must remain blocked while children may own a CWD"
        );

        *child_release.0.lock() = true;
        child_release.1.notify_all();
        *reader_release.0.lock() = true;
        reader_release.1.notify_all();
        for _ in 0..STUCK_CHILDREN {
            reader_done_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("all reaper-owned readers finish");
        }
        assert_eq!(
            manager.flush_teardown_with_timeout(Duration::from_secs(1), &[]),
            Ok(())
        );
    }

    #[cfg(unix)]
    #[test]
    fn dtach_kill_does_not_stall_teardown_flush() {
        if SessionBackend::Dtach.resolve() != ResolvedBackend::Dtach {
            return;
        }

        let (manager, _events) = PtyManager::new(SessionBackend::Dtach);
        let cwd = std::env::temp_dir().to_string_lossy().into_owned();
        let plan = TerminalLaunchPlan {
            route: ShellType::Default,
            initial_command: Some(crate::backend::TerminalLaunchCommand {
                program: "/bin/sh".to_string(),
                args: vec!["-c".to_string(), "sleep 30".to_string()],
            }),
            environment: Vec::new(),
            project_id: None,
        };
        let terminal_id = manager
            .create_terminal_with_plan(&cwd, &plan)
            .expect("create dtach-backed PTY");
        let session_name = ResolvedBackend::Dtach.session_name(&terminal_id);
        let socket_path = ResolvedBackend::Dtach
            .socket_path(&session_name)
            .expect("dtach socket path");
        let socket_deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !socket_path.exists() && std::time::Instant::now() < socket_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(socket_path.exists(), "dtach session socket was not created");

        manager.kill(&terminal_id);
        let (done_tx, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            manager.flush_teardown();
            let _ = done_tx.send(());
        });

        done_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("dtach teardown flush must complete");
        assert!(
            !socket_path.exists(),
            "dtach session socket must be removed"
        );
    }

    /// A dtach session started without a scope (an older Okena, or scopes
    /// off) is moved into one when a restarted daemon reattaches it.
    #[cfg(target_os = "linux")]
    #[test]
    fn reattached_unscoped_dtach_session_is_moved_into_a_pane_scope() {
        if SessionBackend::Dtach.resolve() != ResolvedBackend::Dtach {
            return;
        }
        let cwd = std::env::temp_dir().to_string_lossy().into_owned();
        let plan = TerminalLaunchPlan {
            route: ShellType::Default,
            initial_command: Some(crate::backend::TerminalLaunchCommand {
                program: "/bin/sh".to_string(),
                args: vec!["-c".to_string(), "sleep 30".to_string()],
            }),
            environment: Vec::new(),
            project_id: None,
        };
        let cgroup_of =
            |pid: i32| std::fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap_or_default();

        let (first, _first_events) = PtyManager::new(SessionBackend::Dtach);
        let terminal_id = first
            .create_terminal_with_plan(&cwd, &plan)
            .expect("create dtach-backed PTY");
        let session_name = ResolvedBackend::Dtach.session_name(&terminal_id);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let program = loop {
            if let Some(&pid) =
                crate::session_backend::dtach_session_programs(&session_name).first()
            {
                break pid;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "dtach session never started"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(
            !cgroup_of(program).contains(crate::pane_scope::PANE_SCOPE_PREFIX),
            "scopes are off in the first manager"
        );

        let limits = crate::pane_scope::PaneMemoryLimits {
            enabled: true,
            memory_high: "1G".parse().expect("limit"),
            memory_max: "2G".parse().expect("limit"),
            memory_swap_max: "512M".parse().expect("limit"),
        };
        let (second, _second_events) = PtyManager::new(SessionBackend::Dtach);
        second.set_pane_memory_limits(limits.clone());
        second
            .create_or_reconnect_terminal_with_plan(Some(&terminal_id), &cwd, &plan)
            .expect("reattach");
        let scoped = crate::pane_scope::scope_command_prefix(&limits, &terminal_id).is_some();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut adopted = false;
        while scoped && !adopted && std::time::Instant::now() < deadline {
            adopted = cgroup_of(program).contains(crate::pane_scope::PANE_SCOPE_PREFIX);
            std::thread::sleep(Duration::from_millis(20));
        }
        let cgroup = cgroup_of(program);
        let adopted_limits: Vec<String> = ["memory.high", "memory.max", "memory.swap.max"]
            .iter()
            .map(|file| {
                let dir = cgroup.trim().strip_prefix("0::").unwrap_or_default();
                std::fs::read_to_string(format!("/sys/fs/cgroup{dir}/{file}"))
                    .unwrap_or_default()
                    .trim()
                    .to_string()
            })
            .collect();

        second.kill(&terminal_id);
        assert_eq!(
            second.flush_teardown_with_timeout(Duration::from_secs(5), &[]),
            Ok(())
        );
        drop(first);
        assert_eq!(adopted, scoped, "cgroup: {cgroup}");
        if adopted {
            assert_eq!(
                adopted_limits,
                [
                    (1u64 << 30).to_string(),
                    (2u64 << 30).to_string(),
                    (512u64 << 20).to_string()
                ],
                "cgroup: {cgroup}"
            );
        }
    }

    /// A restarted daemon reattaches a surviving dtach session with the
    /// launch plan it has now (e.g. a resume command). The original program
    /// must keep running and the new command must not run; only once the
    /// session is gone does the plan create it, exactly once.
    #[cfg(target_os = "linux")]
    #[test]
    fn reattached_dtach_session_keeps_its_program_and_skips_the_new_command() {
        if SessionBackend::Dtach.resolve() != ResolvedBackend::Dtach {
            return;
        }

        /// Ends the session and removes the marker even when an assertion
        /// fails: dropping a manager only detaches.
        struct Cleanup {
            session_name: Option<String>,
            marker: std::path::PathBuf,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Some(session_name) = &self.session_name {
                    ResolvedBackend::Dtach.kill_session(session_name);
                }
                let _ = std::fs::remove_file(&self.marker);
            }
        }

        let cwd = std::env::temp_dir().to_string_lossy().into_owned();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after the epoch")
            .as_nanos();
        let mut cleanup = Cleanup {
            session_name: None,
            marker: std::env::temp_dir().join(format!(
                "okena-reattach-runs-{}-{stamp}",
                std::process::id()
            )),
        };
        let marker = cleanup.marker.clone();
        let plan = |name: &str| TerminalLaunchPlan {
            route: ShellType::Default,
            initial_command: Some(crate::backend::TerminalLaunchCommand {
                program: "/bin/sh".to_string(),
                args: vec![
                    "-c".to_string(),
                    format!("echo {name} >> \"$1\"; exec sleep 30"),
                    "sh".to_string(),
                    marker.to_string_lossy().into_owned(),
                ],
            }),
            environment: Vec::new(),
            project_id: None,
        };
        let runs = || std::fs::read_to_string(&marker).unwrap_or_default();
        let wait_until = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !done() {
                assert!(std::time::Instant::now() < deadline, "timed out: {what}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };

        let (first, _first_events) = PtyManager::new(SessionBackend::Dtach);
        let terminal_id = first
            .create_terminal_with_plan(&cwd, &plan("original"))
            .expect("create dtach-backed PTY");
        let session_name = ResolvedBackend::Dtach.session_name(&terminal_id);
        cleanup.session_name = Some(session_name.clone());
        let socket_path = ResolvedBackend::Dtach
            .socket_path(&session_name)
            .expect("dtach socket path");
        // The master holds one socket fd to listen on and one per attached client.
        let master_fds = || {
            find_pids_for_unix_sockets(std::slice::from_ref(&socket_path))
                .remove(&socket_path)
                .unwrap_or_default()
                .len()
        };
        // A program shows once per master fd; compare the distinct pids.
        let programs = || {
            crate::session_backend::dtach_session_programs(&session_name)
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
        };
        wait_until("the original command runs", &|| runs() == "original\n");
        wait_until("the first client attaches", &|| master_fds() == 2);
        let original = programs();
        assert!(!original.is_empty(), "the session runs its program");

        // The daemon that launched the session goes away, as on a restart.
        drop(first);
        wait_until("the first client detaches", &|| master_fds() == 1);

        let (second, _second_events) = PtyManager::new(SessionBackend::Dtach);
        second
            .create_or_reconnect_terminal_with_plan(Some(&terminal_id), &cwd, &plan("resumed"))
            .expect("reattach");
        wait_until("the second client attaches", &|| master_fds() == 2);
        assert_eq!(
            programs(),
            original,
            "the original program must survive the reattach"
        );
        assert_eq!(
            runs(),
            "original\n",
            "reattach must not run the new command"
        );

        second.kill(&terminal_id);
        assert_eq!(
            second.flush_teardown_with_timeout(Duration::from_secs(5), &[]),
            Ok(())
        );

        let (third, _third_events) = PtyManager::new(SessionBackend::Dtach);
        third
            .create_or_reconnect_terminal_with_plan(Some(&terminal_id), &cwd, &plan("resumed"))
            .expect("recreate");
        wait_until("the plan runs on a new session", &|| {
            runs() == "original\nresumed\n"
        });
        // A second run would land right behind the first.
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(runs(), "original\nresumed\n", "the plan runs exactly once");
        third.kill(&terminal_id);
        assert_eq!(
            third.flush_teardown_with_timeout(Duration::from_secs(5), &[]),
            Ok(())
        );
    }

    /// A pane outlives the Okena that launched it, so its `$OKENA_TTY` goes
    /// stale and an agent hook ends up writing status into whatever pane
    /// inherited that pty number. The pointer file is what keeps the pane's
    /// current device findable, so spawning must publish it and a session kill
    /// must drop it — otherwise it names a number the next pane inherits.
    #[cfg(unix)]
    #[test]
    fn terminal_publishes_and_revokes_its_tty_pointer() {
        let (manager, _events) = PtyManager::new(SessionBackend::None);
        let cwd = std::env::temp_dir().to_string_lossy().into_owned();
        let plan = TerminalLaunchPlan {
            route: ShellType::Default,
            initial_command: Some(crate::backend::TerminalLaunchCommand {
                program: "/bin/sh".to_string(),
                args: vec!["-c".to_string(), "sleep 30".to_string()],
            }),
            environment: Vec::new(),
            project_id: None,
        };
        let terminal_id = manager
            .create_terminal_with_plan(&cwd, &plan)
            .expect("create PTY");

        let pointer = crate::tty_pointer::path_for(&terminal_id).expect("pointer path");
        let device = std::fs::read_to_string(&pointer).expect("pointer must be published");
        let device = device.trim();
        assert!(
            std::path::Path::new(device).exists(),
            "pointer must name the pane's live pty, got {device:?}"
        );

        manager.kill(&terminal_id);
        assert_eq!(
            manager.flush_teardown_with_timeout(Duration::from_secs(5), &[]),
            Ok(()),
            "teardown must complete"
        );
        assert!(!pointer.exists(), "pointer must not outlive the pane");
    }

    #[derive(Default)]
    struct RecordingSink {
        published: Mutex<Vec<(String, Vec<u8>)>>,
    }

    impl PtyOutputSink for RecordingSink {
        fn publish(&self, terminal_id: String, data: Vec<u8>) -> u64 {
            self.published.lock().push((terminal_id, data));
            1
        }
    }

    #[test]
    fn stale_generation_output_is_not_published_to_sink() {
        let old = PtyGeneration(1);
        let current = PtyGeneration(2);
        let instances = Arc::new(Mutex::new(PtyInstances::default()));
        instances.lock().publish("reconnected", current);
        let shutdown = Arc::new(PtyShutdownState::new("reconnected".to_string(), old));
        let (tx, events) = async_channel::bounded(4);
        let sink = Arc::new(RecordingSink::default());

        PtyManager::read_loop(
            "reconnected".to_string(),
            Box::new(std::io::Cursor::new(b"stale".to_vec())),
            tx,
            shutdown,
            || None,
            Some(sink.clone()),
            instances,
        );

        assert!(sink.published.lock().is_empty());
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn unverified_teardown_is_scoped_to_its_own_terminal() {
        let tracker = TeardownTracker::default();
        tracker.mark_unverified("term-a");
        let term_a_unreleased = Err(TeardownIncomplete::Unreleased(vec!["term-a".to_string()]));

        assert_eq!(
            tracker.flush_timeout(
                Duration::ZERO,
                &["term-a".to_string(), "term-b".to_string()]
            ),
            term_a_unreleased,
            "the terminal that failed must block its own destructive flush, and only it is named"
        );
        assert_eq!(
            tracker.flush_timeout(Duration::ZERO, &["term-b".to_string()]),
            Ok(()),
            "an unrelated terminal must not inherit that failure"
        );
        assert_eq!(
            tracker.flush_timeout(Duration::ZERO, &["term-a".to_string()]),
            term_a_unreleased,
            "reading the failure must not consume it"
        );

        // A plain drain must not erase the signal either.
        tracker.flush();
        assert_eq!(
            tracker.flush_timeout(Duration::ZERO, &["term-a".to_string()]),
            term_a_unreleased
        );

        tracker.mark_verified("term-a");
        assert_eq!(
            tracker.flush_timeout(Duration::ZERO, &["term-a".to_string()]),
            Ok(()),
            "a later successful teardown clears the terminal"
        );
    }

    /// A finished hook's terminal stays in the project after its PTY is gone, so
    /// worktree removal kills an id this manager no longer owns.
    #[test]
    fn killing_a_terminal_without_a_pty_does_not_block_teardown() {
        let (manager, _events) = PtyManager::new(SessionBackend::None);
        let terminal_id = "finished-hook".to_string();

        manager.kill(&terminal_id);

        assert_eq!(
            manager.flush_teardown_with_timeout(
                Duration::from_secs(2),
                std::slice::from_ref(&terminal_id)
            ),
            Ok(())
        );
    }

    #[cfg(unix)]
    #[test]
    fn killing_a_terminal_without_a_pty_keeps_an_earlier_failure() {
        let (manager, _events) = PtyManager::new(SessionBackend::None);
        let terminal_id = "leaked-descendants".to_string();
        manager.teardown_tracker.mark_unverified(&terminal_id);

        manager.kill(&terminal_id);

        assert_eq!(
            manager.flush_teardown_with_timeout(
                Duration::from_secs(2),
                std::slice::from_ref(&terminal_id)
            ),
            Err(TeardownIncomplete::Unreleased(vec![terminal_id.clone()]))
        );
    }

    #[test]
    fn teardown_flush_waits_for_pending_work() {
        let tracker = Arc::new(TeardownTracker::default());
        tracker.queued();

        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let waiter_tracker = Arc::clone(&tracker);
        let waiter = std::thread::spawn(move || {
            started_tx
                .send(())
                .expect("announce teardown flush waiter start");
            waiter_tracker.flush();
            done_tx
                .send(())
                .expect("announce teardown flush waiter completion");
        });

        started_rx.recv().expect("teardown flush waiter must start");
        assert!(matches!(done_rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        tracker.completed();
        done_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("flush returns after completion");
        waiter.join().expect("teardown flush waiter must join");
    }

    #[cfg(not(windows))]
    #[test]
    fn a_brief_file_reference_is_spawned_through_the_wrapper() {
        let (manager, _events) = PtyManager::new(SessionBackend::None);
        let plan = TerminalLaunchPlan::for_shell(ShellType::Custom {
            path: "claude".into(),
            args: vec![
                "--session-id".into(),
                "abc".into(),
                crate::brief_file::reference(std::path::Path::new("/b/1.md")),
            ],
        });
        let cmd = manager.build_terminal_command("t-1", "/tmp", &plan, &[]);
        let argv: Vec<String> = cmd
            .get_argv()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(argv[0], "/bin/sh");
        assert_eq!(
            argv[3..],
            [
                "okena-brief",
                "3",
                "/b/1.md",
                "claude",
                "--session-id",
                "abc"
            ]
        );
    }

    #[test]
    fn drained_manager_can_switch_session_backend_preference() {
        let (manager, _events) = PtyManager::new(SessionBackend::None);

        manager
            .begin_session_backend_reconfiguration()
            .expect("begin reconfiguration");
        manager
            .ensure_session_backend_reconfigurable()
            .expect("new manager is drained");
        manager.apply_session_backend(SessionBackend::Tmux);

        assert_eq!(manager.session_backend_preference(), SessionBackend::Tmux);
        assert!(!manager.instances.lock().backend_reconfiguration);
    }

    #[test]
    fn backend_reconfiguration_fence_rejects_stale_creation_until_released() {
        let (manager, _events) = PtyManager::new(SessionBackend::None);

        manager
            .begin_session_backend_reconfiguration()
            .expect("begin reconfiguration");
        manager
            .ensure_session_backend_reconfigurable()
            .expect("manager remains drained");

        let error = manager
            .create_or_reconnect_terminal_with_plan(
                Some("stale-launch"),
                ".",
                &TerminalLaunchPlan::for_shell(ShellType::Default),
            )
            .expect_err("stale creation must not select the old route");
        assert!(error.to_string().contains("reconfiguration is in progress"));
        assert!(manager.terminals.lock().is_empty());
        assert!(manager.instances.lock().creating.is_empty());

        manager.cancel_session_backend_reconfiguration();
        assert!(!manager.instances.lock().backend_reconfiguration);
    }
}
