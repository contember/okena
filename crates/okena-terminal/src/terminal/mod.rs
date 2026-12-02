use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config as TermConfig, Term};
use alacritty_terminal::vte::ansi::{
    CursorShape as VteCursorShape, CursorStyle as VteCursorStyle, Processor,
};
use okena_core::agent_session::AgentSession;
use okena_core::agent_status::AgentStatus;
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::time::Instant;

mod ansi_snapshot;
mod app_version;
mod archive;
mod child_processes;
#[cfg(target_os = "linux")]
pub(crate) use child_processes::linux_children;
mod composition;
mod event_listener;
mod history_selection;
mod idle;
mod io;
mod links;
mod meta;
mod modes;
mod mouse;
mod osc_sidecar;
mod program_status;
mod prompt_jump;
mod prompt_marks;
mod render;
mod resize;
mod resize_authority;
mod scroll;
mod scrollback;
mod search;
mod selection;
mod transport;
mod types;
mod url_detect;

#[cfg(test)]
mod tests;

pub use app_version::set_app_version;
pub use child_processes::{
    foreground_command, has_child_processes, has_no_child_processes, process_name,
};
pub use event_listener::set_process_palette;
pub use links::UrlScanCache;
pub use modes::TerminalModeState;
pub use resize_authority::{
    claim_remote_resize_if_allowed, claim_resize_authority_local, claim_resize_authority_remote,
    claim_resize_authority_remote_owner, is_resize_authority_local, release_remote_resize_owner,
    resize_authority_snapshot,
};
pub use scrollback::{HistoryView, LIVE_HISTORY_LINES};
pub use transport::TerminalTransport;
pub use types::{
    AppCursorShape, ClipboardReadResponder, DEFAULT_SCROLLBACK_LINES, DetectedLink,
    MAX_SCROLLBACK_LINES, MIN_SCROLLBACK_LINES, PromptMark, PromptMarkKind, ResizeState,
    SelectionState, TerminalOptions, TerminalProgress, TerminalProgressState, TerminalSize,
    process_scrollback_lines, scrollback_memory_bytes, set_process_scrollback_lines,
};

pub use osc_sidecar::TerminalNotification;

use event_listener::{ClipboardQueues, CurrentState, SharedTitle, ZedEventListener};
use osc_sidecar::OscSidecar;
use prompt_marks::{PromptSidecar, PromptTracker};
use scrollback::Scrollback;
use types::FocusReportState;

#[derive(Debug, Clone, Copy)]
pub(super) struct InputRepaintRequest {
    after_output_epoch: u64,
    expires_at: Instant,
}

/// The cursor and the one line changed besides the cursor cell, if any, with
/// that row's number of non-blank cells.
pub(super) type RewriteFrame = (
    alacritty_terminal::index::Point,
    Option<(alacritty_terminal::term::LineDamageBounds, usize)>,
);

/// A terminal instance wrapping alacritty_terminal
/// Terminal emulator state.
///
/// # Threading model
///
/// `Terminal` is always stored behind `Arc` (in `TerminalsRegistry`) and all
/// methods take `&self`, using interior mutability for mutation. Three
/// execution contexts access the struct:
///
/// 1. **GPUI thread** — the main UI thread. Runs `process_output` (via the
///    batched PTY event loop in `Okena`), all rendering (`with_content`),
///    user-input methods, resize, selection, scroll, and idle-detection reads.
///    This is where the vast majority of field access happens.
///
/// 2. **Tokio reader task** (remote connections only) — calls `enqueue_output`
///    to buffer incoming data without holding `term.lock()`. Only touches
///    `pending_output`, output epochs, `dirty`, and `last_output_time`.
///
/// 3. **Resize debounce timer** — a short-lived `std::thread::spawn` that
///    flushes a trailing-edge resize after the debounce window. Only touches
///    `resize_state` and `transport`.
///
/// The PTY reader OS thread does **not** touch `Terminal` directly — it sends
/// `PtyEvent::Data` through an `async_channel`, which the GPUI thread drains.
///
/// # Synchronization primitives
///
/// - **`Arc<Mutex<T>>`** — the `Arc` is needed when the value is shared with a
///   sub-struct (`ZedEventListener`, `OscSidecar`) or handed to a background
///   thread (`resize_state`). The `Mutex` (from `parking_lot`) provides
///   interior mutability.
///
/// - **`Mutex<T>`** — interior mutability for fields that don't need to be
///   shared outside the `Terminal` struct. All current `Mutex`-only fields are
///   accessed exclusively from the GPUI thread; the `Mutex` is required
///   because `&self` methods need interior mutability, not because multiple
///   threads contend.
///
/// - **`AtomicBool` / `AtomicU64`** — lock-free signaling between the GPUI
///   thread and the tokio reader task (for `dirty` and output epochs), or between
///   the GPUI thread's output path and its render path (for `content_generation`,
///   `waiting_for_input`, `had_user_input`) to avoid mutex overhead on every
///   frame.
pub struct Terminal {
    // ── Immutable after construction ─────────────────────────────────
    /// Unique identifier for this terminal instance. Immutable after
    /// construction; read freely from any thread.
    pub terminal_id: String,

    /// I/O transport (local PTY or remote WebSocket). Immutable ref after
    /// construction. `Arc` for sharing with `ZedEventListener`, `OscSidecar`,
    /// and the resize debounce timer.
    pub(super) transport: Arc<dyn TerminalTransport>,

    /// History rows kept in the grid before older ones are archived.
    /// Immutable; [`LIVE_HISTORY_LINES`] outside tests.
    live_history_lines: usize,

    /// Initial working directory passed at creation time. Immutable.
    /// Used as fallback when the shell has not yet reported its cwd via OSC 7.
    pub(super) initial_cwd: String,

    // ── GPUI-thread only ─────────────────────────────────────────────
    // All fields below are accessed exclusively from the GPUI thread.
    // `Mutex` provides interior mutability for `&self` methods, not
    // cross-thread safety.
    /// ANSI parser state (alacritty_terminal `Term`). Locked by
    /// `process_output`, `with_content`, `resize`, `scroll`, and selection
    /// methods — all on the GPUI thread. The `Arc` is structural: it doesn't
    /// get cloned, but `Terminal` requires `Send + Sync` and `Term` is
    /// mutated through `&self`.
    pub(super) term: Arc<Mutex<Term<ZedEventListener>>>,

    /// VTE byte processor. Locked together with `term` in `process_output`
    /// and `drain_pending_output`. GPUI thread only.
    pub(super) processor: Mutex<Processor>,

    /// History older than the grid's live rows, compressed, plus the scroll
    /// position and selection on the history-wide line numbering. Always
    /// locked after `term`. GPUI thread only.
    scrollback: Mutex<Scrollback>,

    /// Mouse/keyboard selection state. GPUI thread only (selection start,
    /// update, finish, cancel — all driven by UI events).
    pub(super) selection_state: Mutex<SelectionState>,

    /// IME text still being composed; see `composition.rs`. GPUI thread only.
    pub(super) marked_text: Mutex<Option<String>>,

    /// Cumulative scroll delta in the scrollback buffer. GPUI thread only
    /// (scroll, scroll_page). The `Mutex` is for interior mutability; no
    /// cross-thread contention.
    pub(super) scroll_offset: Mutex<i32>,

    /// Terminal title set by OSC 0/1/2 sequences. `Arc` shared with
    /// `ZedEventListener` (which lives inside `Term`): the listener writes
    /// on title-change events during `process_output`; `title()` and
    /// `title_stamp()` read it. Both happen on the GPUI thread.
    pub(super) title: Arc<SharedTitle>,

    /// Bell notification flag. `Arc` shared with `ZedEventListener`: set on
    /// BEL during `process_output`, cleared by the render path on focus.
    /// GPUI thread only.
    pub(super) has_bell: Arc<Mutex<bool>>,

    /// One-shot "the bell rang since last drain" edge. `Arc` shared with
    /// `ZedEventListener`: set on BEL alongside `has_bell`, consumed (swapped
    /// to false) by the PTY event loop so a bell raises a desktop notification
    /// exactly once instead of on every batch while `has_bell` stays set.
    pub(super) bell_pending: Arc<AtomicBool>,

    /// Unix millis of the last bell / desktop notification the daemon's PTY
    /// loop drained, 0 when none yet. Published in the state so clients that
    /// do not stream this terminal can still flag it.
    pub(super) last_bell_at: AtomicU64,
    pub(super) last_notification_at: AtomicU64,

    /// "The user marked this pane unread by hand" flag. Holds `has_bell`
    /// against the render path's clear-on-focus, so marking the pane you are
    /// looking at actually sticks; released when focus leaves, so the next
    /// visit clears the bell like any other. GPUI thread only.
    pub(super) manual_unread: AtomicBool,

    /// Sticky "this pane raised a desktop notification" flag, mirroring
    /// `has_bell` but for OSC 9/777 alerts. Set by the app when it actually
    /// fires a notification (so it already honors the user's settings and the
    /// focused-pane suppression); drives the pane's attention border; cleared
    /// on focus. Not shared with the listener — GPUI thread only.
    pub(super) has_notification: AtomicBool,

    /// Pending OSC 52 clipboard writes requested by the running app. `Arc`
    /// shared with `ZedEventListener`: pushed during `process_output`, then
    /// drained by the GPUI activity handler (or render fallback).
    /// GPUI thread only.
    pub(super) pending_clipboard: Arc<Mutex<Vec<String>>>,

    /// Pending OSC 52 clipboard *read* requests (`OSC 52 ; c ; ?`) from the
    /// running app, each carrying the formatter that turns clipboard text
    /// into the PTY reply. `Arc` shared with `ZedEventListener`: pushed on
    /// `ClipboardLoad` during `process_output`, drained on the GPUI thread
    /// (in the PTY event loop, where the settings gate and the system
    /// clipboard are reachable) via `answer_clipboard_reads` /
    /// `drop_clipboard_reads`. GPUI thread only.
    pub(super) pending_clipboard_reads: Arc<Mutex<Vec<ClipboardReadResponder>>>,

    /// Theme palette used to answer OSC 10/11/12/4 color queries from
    /// terminal apps. `Arc` shared with `ZedEventListener`: the render path
    /// pushes the current theme via `push_palette`, and the listener reads
    /// it when composing color-query responses. GPUI thread only.
    pub(super) palette: Arc<Mutex<Option<okena_core::theme::ThemeColors>>>,

    /// Working directory most recently reported by the shell via OSC 7.
    /// `None` until the shell sends its first `ESC ] 7 ; file://...`
    /// sequence. `Arc` shared with `OscSidecar` (the sidecar writes on
    /// parse, GPUI reads via `reported_cwd`). GPUI thread only.
    pub(super) reported_cwd: Arc<Mutex<Option<String>>>,

    /// Pending `OSC 9` / `OSC 777` desktop notifications. `Arc` shared with
    /// `OscSidecar`: pushed during `process_output`, drained by the GPUI
    /// thread in the PTY event loop via `take_pending_notifications`. GPUI
    /// thread only.
    pub(super) pending_notifications: Arc<Mutex<Vec<TerminalNotification>>>,

    /// Active `OSC 9 ; 4` (ConEmu / Windows Terminal) progress report, or
    /// `None` when no progress is being shown. `Arc` shared with `OscSidecar`:
    /// the sidecar overwrites it on each `OSC 9 ; 4` (and clears it to `None`
    /// on `st=0`), GPUI reads via `progress`. GPUI thread only.
    pub(super) progress: Arc<Mutex<Option<TerminalProgress>>>,

    /// Latest agent status reported via the agent-status OSC (`OSC 9001`), or
    /// `None` when never set / cleared. `Arc` shared with `OscSidecar`: the
    /// sidecar overwrites it on each sequence, GPUI reads via `agent_status`.
    /// Runtime-only (never persisted). GPUI thread only.
    pub(super) agent_status: Arc<Mutex<Option<AgentStatus>>>,

    /// One-shot "remote-visible state changed since last drain" edge. `Arc`
    /// shared with `OscSidecar`: any runtime-only signal whose change remote
    /// clients should see (currently agent status, `OSC 9001`) stores into it,
    /// and the PTY event loop consumes it via `take_remote_dirty` to bump the
    /// remote `state_version` so remote / mobile clients re-fetch. Generic by
    /// design — a new such signal (e.g. progress, `OSC 9;4`) sets this same flag
    /// instead of growing its own changed-edge + per-feature drain in
    /// `okena-app`. Mirrors `bell_pending`.
    pub(super) remote_dirty: Arc<AtomicBool>,

    /// Durable agent session captured from the agent-status OSC `lbl=` (`agent`
    /// + `session_id` + `transcript_path`). `Arc` shared with `OscSidecar`.
    ///
    /// Unlike `agent_status` this is **sticky** — it survives `st=clear` —
    /// because it's the pane's session identity used for resume + transcript
    /// stats, and is persisted into `workspace.json` by the app layer (so,
    /// unlike agent status, it is *not* runtime-only).
    pub(super) agent_session: Arc<Mutex<Option<AgentSession>>>,

    /// One-shot "agent session changed since last drain" edge, shared with
    /// `OscSidecar`. Set when `agent_session` changes; the PTY event loop drains
    /// it via `take_agent_session_dirty` to persist the new session.
    pub(super) agent_session_dirty: Arc<AtomicBool>,
    pub(super) pending_agent_sessions: Arc<Mutex<Vec<AgentSession>>>,

    /// Per-renderer focus state for DEC focus reports. A terminal can appear
    /// in multiple windows, so focus reports are derived from the aggregate
    /// instead of whichever view rendered last.
    focus_report_state: Mutex<FocusReportState>,

    /// VTE sidecar parser for OSC/CSI sequences (OSC 7 cwd, OSC 9
    /// notifications, XTVERSION) that alacritty_terminal either ignores or
    /// answers differently than Okena wants. GPUI thread only
    /// (`process_output` and `drain_pending_output`).
    pub(super) osc_sidecar: Mutex<OscSidecar>,

    /// Byte-splitting sidecar for OSC 133 shell-integration marks. Runs
    /// in lockstep with the main `processor` so cursor positions can be
    /// snapshotted at the exact byte each mark arrives. GPUI thread only.
    pub(super) prompt_sidecar: Mutex<PromptSidecar>,

    /// Ring buffer of captured OSC 133 prompt marks. Written during
    /// `process_output`, read by `prompt_marks` and `jump_to_prompt_*`.
    /// GPUI thread only.
    pub(super) prompt_tracker: Mutex<PromptTracker>,

    /// One-shot "a command finished (OSC 133 ;D) since last drain" edge.
    /// Set in `process_output` when the prompt sidecar records a
    /// `CommandFinished` mark, consumed (swapped to false) by the PTY event
    /// loop so a finished command bumps the owning project's activity
    /// timestamp exactly once. Mirrors `bell_pending`; not Arc-shared since it
    /// is only ever set on the GPUI thread. GPUI thread only.
    pub(super) command_finished_pending: AtomicBool,

    /// Reverse index into the current list of `PromptStart` marks (0 =
    /// newest). `Some` while the user is walking through prompts with
    /// `jump_to_prompt_above/below`; reset to `None` on any output or
    /// scroll so the next walk starts from the most recent prompt again.
    /// GPUI thread only.
    pub(super) prompt_jump_index: Mutex<Option<usize>>,

    /// The cursor and the one changed line at the previous
    /// `take_single_line_rewrite`, or `None` when that output was not a
    /// candidate rewrite. Host reactor thread only.
    pub(super) previous_rewrite: Mutex<Option<RewriteFrame>>,

    /// Reverse index into the current list of prompts that produced a
    /// non-zero exit code (0 = newest failure). `Some` while the user is
    /// walking through failed commands with
    /// `jump_to_prev/next_failed_command`; reset to `None` on any output or
    /// scroll so the next walk starts from the most recent failure again.
    /// GPUI thread only.
    pub(super) failed_jump_index: Mutex<Option<usize>>,

    /// Shell process PID. Set by `set_shell_pid` (called from GPUI thread
    /// after PTY spawn), read by `shell_pid` and `can_rewrite_shell_input`.
    /// GPUI thread only.
    pub(super) shell_pid: Mutex<Option<u32>>,

    /// Timestamp of when the user last viewed this terminal (set on blur
    /// via `mark_as_viewed`). Compared against `last_output_time` to
    /// determine `has_unseen_output`. GPUI thread only.
    ///
    /// The `Arc` is historical — the value is never cloned; a plain `Mutex`
    /// would suffice.
    pub(super) last_viewed_time: Arc<Mutex<Instant>>,

    // ── GPUI + resize debounce timer ─────────────────────────────────
    /// Terminal size, debounce state, and pending PTY resize. `Arc` is
    /// required: a clone is handed to the short-lived debounce timer thread
    /// (`std::thread::spawn` in `resize`) which flushes the trailing-edge
    /// resize after the debounce window.
    pub resize_state: Arc<Mutex<ResizeState>>,

    // ── Cross-thread (GPUI + tokio reader task) ──────────────────────
    // These fields are touched by the remote-connection tokio reader task
    // via `enqueue_output`. The tokio task buffers data and sets flags;
    // the GPUI thread drains and clears them.
    /// Buffer for remote-connection output. Written by the tokio reader
    /// task (`enqueue_output`), drained by the GPUI thread
    /// (`drain_pending_output` inside `with_content`). Decouples the tokio
    /// task from `term.lock()`, preventing lock contention that would
    /// freeze the UI.
    pub(super) pending_output: Mutex<Vec<u8>>,

    /// Monotonic arrival epoch for local and remotely enqueued output. Input
    /// captures the next epoch as its causal repaint boundary.
    pub(super) output_epoch: AtomicU64,

    /// Last remote-output epoch represented by `pending_output`. Updated while
    /// holding `pending_output` so a drain captures bytes and epoch atomically.
    pub(super) pending_output_epoch: AtomicU64,

    /// Highest output epoch incorporated into the terminal model.
    pub(super) processed_output_epoch: AtomicU64,

    /// Output-after-input promotion request. The epoch prevents pre-input
    /// backlog from consuming it; expiry prevents an unanswered input from
    /// promoting unrelated output indefinitely.
    pub(super) input_repaint_request: Mutex<Option<InputRepaintRequest>>,

    /// Content-changed flag. Set by `process_output` (GPUI) and
    /// `enqueue_output` (tokio). Cleared by `take_dirty` (GPUI render).
    /// `AtomicBool` for lock-free cross-thread signaling.
    pub(super) dirty: AtomicBool,

    /// Timestamp of last terminal output. Written by `process_output`
    /// (GPUI), `enqueue_output` (tokio), and `clear_waiting` (GPUI). Read
    /// by idle-detection methods on the GPUI thread.
    ///
    /// The `Arc` is historical — the value is never cloned; a plain `Mutex`
    /// would suffice since `Terminal` is already behind `Arc`.
    pub(super) last_output_time: Arc<Mutex<Instant>>,

    // ── Atomics (lock-free render reads) ─────────────────────────────
    // These use atomics so the GPUI render path can read them without
    // taking a mutex on every frame.
    /// Monotonically-increasing counter bumped on every `process_output`,
    /// `drain_pending_output`, resize, scroll, and selection change. Used
    /// by `UrlDetector` and `SearchBar` to skip redundant work when
    /// content hasn't changed. GPUI thread only (despite being atomic —
    /// the atomic avoids locking, not cross-thread access).
    pub(super) content_generation: AtomicU64,

    /// Output batches with no content commands (titles, unfinished escapes,
    /// or input ignored by the parser).
    /// Subtracted from content_generation for activity-driven content repaints;
    /// the original generation still drives notifications and activity delivery.
    /// Access both counters only on the same owning reactor thread: GPUI for
    /// desktop mirrors, the daemon reactor for its terminals. Atomic storage
    /// does not make the derived pair safe to read on a background thread.
    pub(super) non_content_output_generations: AtomicU64,

    /// Latest broadcaster sequence incorporated into the terminal model.
    pub(super) processed_output_sequence: AtomicU64,

    /// Cached "waiting for input" state. Written by the GPUI idle-check
    /// loop (`set_waiting_for_input`), read lock-free by renderers
    /// (`is_waiting_for_input`). Atomic avoids mutex overhead in the
    /// render hot path.
    pub(super) waiting_for_input: AtomicBool,

    /// Whether the user has ever typed into this terminal. Set on
    /// `send_input` / `send_paste` / `send_raw_input` (GPUI thread), read
    /// lock-free by the idle-detection loop. Prevents flagging fresh
    /// terminals as idle before the user has interacted.
    pub(super) had_user_input: AtomicBool,

    /// Unix millis of the last input someone deliberately sent — typing,
    /// pasting, an instruction from the agent panel — or `0` if none has.
    /// Focus and mouse reports don't count. Read by the daemon to outdate what
    /// an agent said before it was answered.
    pub(super) last_input_at: AtomicU64,

    /// The exact `TermConfig` handed to `Term::new`, kept so
    /// `set_scrollback_lines` can re-apply an otherwise-identical config with
    /// only `scrolling_history` changed. alacritty's `Term::set_options`
    /// resets the kitty-keyboard stacks when that flag differs and always
    /// re-emits a title event, so the re-applied config must match this one
    /// in every other field.
    pub(super) term_config: Mutex<TermConfig>,
}

impl Terminal {
    /// Create a new terminal, sized from the process-wide scrollback setting
    /// (see [`set_process_scrollback_lines`]). Use [`Terminal::with_options`]
    /// only when this terminal needs a depth different from every other one —
    /// e.g. a client mirror of a project the user cannot currently see.
    pub fn new(
        terminal_id: String,
        size: TerminalSize,
        transport: Arc<dyn TerminalTransport>,
        initial_cwd: String,
    ) -> Self {
        Self::with_options(
            terminal_id,
            size,
            transport,
            initial_cwd,
            TerminalOptions::default(),
        )
    }

    /// Create a new terminal, sizing its scrollback from `options`.
    pub fn with_options(
        terminal_id: String,
        size: TerminalSize,
        transport: Arc<dyn TerminalTransport>,
        initial_cwd: String,
        options: TerminalOptions,
    ) -> Self {
        // Use HollowBlock as a sentinel for "app has not set a cursor shape
        // via DECSCUSR" — no real DECSCUSR code maps to HollowBlock, so if
        // `cursor_style()` returns it we know to fall back to the user
        // setting instead of honoring an app override.
        let config = TermConfig {
            default_cursor_style: VteCursorStyle {
                shape: VteCursorShape::HollowBlock,
                blinking: false,
            },
            // Enable the kitty keyboard protocol. alacritty gates ALL of its
            // keyboard-mode handling (push/pop/set/report of `CSI u` mode
            // sequences) behind this flag — with it off, an app's request to
            // enable the protocol is silently ignored and `term.mode()` never
            // reflects it, so `kitty_keyboard_flags()` would always read false
            // and our encoder (see `input::key_to_bytes`) would never fire.
            kitty_keyboard: true,
            // Accept OSC 52 *read* (paste) sequences in addition to writes.
            // alacritty's default `OnlyCopy` silently drops `OSC 52 ; c ; ?`
            // and never emits `ClipboardLoad`; `CopyPaste` makes it emit the
            // event so Okena can queue the request and decide whether to
            // answer it based on the opt-in `allow_clipboard_read` setting
            // (off by default). The actual security gate lives in Okena, not
            // here — alacritty just hands us the request.
            osc52: alacritty_terminal::term::Osc52::CopyPaste,
            // The grid may hold the whole scrollback, so one burst of output
            // larger than the live rows loses nothing before it is archived;
            // `Scrollback::drain` brings it back to the live rows right after.
            scrolling_history: options.scrollback_lines as usize,
            ..TermConfig::default()
        };
        let term_size = TermSize::new(size.cols as usize, size.rows as usize);

        // Create shared storage for OSC sequence handling and bell
        let title = Arc::new(SharedTitle::default());
        let has_bell = Arc::new(Mutex::new(false));
        let bell_pending = Arc::new(AtomicBool::new(false));
        let pending_clipboard = Arc::new(Mutex::new(Vec::new()));
        let pending_clipboard_reads = Arc::new(Mutex::new(Vec::new()));
        let palette = Arc::new(Mutex::new(None));
        let resize_state = Arc::new(Mutex::new(ResizeState::new(size)));
        let event_listener = ZedEventListener::new(
            title.clone(),
            has_bell.clone(),
            bell_pending.clone(),
            ClipboardQueues {
                writes: pending_clipboard.clone(),
                reads: pending_clipboard_reads.clone(),
            },
            CurrentState {
                palette: palette.clone(),
                resize_state: resize_state.clone(),
            },
            transport.clone(),
            terminal_id.clone(),
        );
        let mut term = Term::new(config.clone(), &term_size, event_listener);
        let mut processor = Processor::new();
        if let Some(modes) = transport.load_terminal_modes(&terminal_id) {
            processor.advance(&mut term, &modes.to_ansi());
        }

        let reported_cwd = Arc::new(Mutex::new(None));
        let pending_notifications = Arc::new(Mutex::new(Vec::new()));
        let progress = Arc::new(Mutex::new(None));
        let agent_status = Arc::new(Mutex::new(None));
        let remote_dirty = Arc::new(AtomicBool::new(false));
        let agent_session = Arc::new(Mutex::new(None));
        let agent_session_dirty = Arc::new(AtomicBool::new(false));
        let pending_agent_sessions = Arc::new(Mutex::new(Vec::new()));
        let osc_sidecar = Mutex::new(OscSidecar::new(
            reported_cwd.clone(),
            pending_notifications.clone(),
            progress.clone(),
            agent_status.clone(),
            remote_dirty.clone(),
            agent_session.clone(),
            agent_session_dirty.clone(),
            pending_agent_sessions.clone(),
            transport.clone(),
            terminal_id.clone(),
        ));

        Self {
            term: Arc::new(Mutex::new(term)),
            scrollback: Mutex::new(Scrollback::new(
                options.scrollback_lines as usize,
                options.live_history_lines,
            )),
            processor: Mutex::new(processor),
            terminal_id,
            resize_state,
            transport,
            selection_state: Mutex::new(SelectionState::default()),
            marked_text: Mutex::new(None),
            scroll_offset: Mutex::new(0),
            title,
            has_bell,
            bell_pending,
            last_bell_at: AtomicU64::new(0),
            last_notification_at: AtomicU64::new(0),
            manual_unread: AtomicBool::new(false),
            has_notification: AtomicBool::new(false),
            pending_clipboard,
            pending_clipboard_reads,
            palette,
            pending_output: Mutex::new(Vec::new()),
            output_epoch: AtomicU64::new(0),
            pending_output_epoch: AtomicU64::new(0),
            processed_output_epoch: AtomicU64::new(0),
            input_repaint_request: Mutex::new(None),
            dirty: AtomicBool::new(false),
            content_generation: AtomicU64::new(0),
            non_content_output_generations: AtomicU64::new(0),
            processed_output_sequence: AtomicU64::new(0),
            initial_cwd,
            live_history_lines: options.live_history_lines,
            reported_cwd,
            pending_notifications,
            progress,
            agent_status,
            remote_dirty,
            agent_session,
            agent_session_dirty,
            pending_agent_sessions,
            focus_report_state: Mutex::new(FocusReportState::default()),
            osc_sidecar,
            prompt_sidecar: Mutex::new(PromptSidecar::new()),
            prompt_tracker: Mutex::new(PromptTracker::new()),
            command_finished_pending: AtomicBool::new(false),
            prompt_jump_index: Mutex::new(None),
            previous_rewrite: Mutex::new(None),
            failed_jump_index: Mutex::new(None),
            last_output_time: Arc::new(Mutex::new(Instant::now())),
            shell_pid: Mutex::new(None),
            waiting_for_input: AtomicBool::new(false),
            had_user_input: AtomicBool::new(false),
            last_input_at: AtomicU64::new(0),
            last_viewed_time: Arc::new(Mutex::new(Instant::now())),
            term_config: Mutex::new(config),
        }
    }

    /// Resize the scrollback of a live terminal.
    ///
    /// Shrinking drops the oldest history at once: archived rows first, then
    /// grid rows (alacritty's `Grid::update_history` frees row allocations
    /// once more than one batch is spare); growing only raises the cap. Used
    /// both when the user edits `scrollback_lines` and when a project is
    /// hidden in every window, where the client mirror does not need history
    /// it cannot show.
    ///
    /// Only the *active* grid is updated, matching alacritty: a terminal
    /// currently in the alternate screen keeps its primary-grid history until
    /// this is called again after it leaves alt-screen.
    pub fn set_scrollback_lines(&self, lines: u32) {
        let mut config = self.term_config.lock();
        if config.scrolling_history == lines as usize {
            return;
        }
        config.scrolling_history = lines as usize;
        let updated = config.clone();
        drop(config);

        let mut term = self.term.lock();
        let mut scrollback = self.scrollback.lock();
        term.set_options(updated);
        scrollback.set_total_lines(lines as usize, self.live_history_lines);
        scrollback.drain(&mut term);
        let topmost = -(scrollback.history_size(&term) as i32);
        drop(scrollback);
        drop(term);

        // Prompt marks above the remaining history have no row any more.
        self.prompt_tracker.lock().drop_marks_above(topmost);
    }

    /// The scrollback depth currently configured for this terminal.
    pub fn scrollback_lines(&self) -> u32 {
        self.term_config.lock().scrolling_history as u32
    }
}
