use alacritty_terminal::index::{Column, Line, Point};

use super::Terminal;
use super::scrollback::HistoryView;

impl Terminal {
    /// Get the terminal title (from OSC sequences)
    pub fn title(&self) -> Option<String> {
        self.title.get()
    }

    /// Changes whenever [`Self::title`] does, without cloning it. Unique per
    /// change across all terminals; 0 while the terminal has never had a title.
    pub fn title_stamp(&self) -> u64 {
        self.title.stamp()
    }

    /// Check if terminal has unread bell notification
    pub fn has_bell(&self) -> bool {
        *self.has_bell.lock()
    }

    /// Take any pending OSC 52 clipboard writes. Called by the GPUI activity
    /// handler (with render as a fallback); returns texts for the system clipboard.
    pub fn take_pending_clipboard_writes(&self) -> Vec<String> {
        std::mem::take(&mut *self.pending_clipboard.lock())
    }

    /// Whether the running app has queued any OSC 52 clipboard *read* requests
    /// (`OSC 52 ; c ; ?`) since the last drain. The PTY event loop checks this
    /// per dirty terminal before deciding whether to read the system clipboard
    /// (only when the opt-in setting is on) or silently drop the requests.
    pub fn has_pending_clipboard_reads(&self) -> bool {
        !self.pending_clipboard_reads.lock().is_empty()
    }

    /// Answer all queued OSC 52 clipboard *read* requests with `content`,
    /// draining the queue. For each queued formatter we build the reply
    /// (`OSC 52 ; c ; <base64> ST`) and write it straight back to the PTY via
    /// the transport — not `send_bytes` — so a clipboard read doesn't set
    /// `had_user_input` or scroll the view, mirroring how color-query replies
    /// are written directly in the event listener. Only call this when the
    /// user has opted into clipboard reads.
    pub fn answer_clipboard_reads(&self, content: &str) {
        let responders = std::mem::take(&mut *self.pending_clipboard_reads.lock());
        for responder in responders {
            let reply = responder(content);
            self.transport
                .send_input(&self.terminal_id, reply.as_bytes());
        }
    }

    /// Drop all queued OSC 52 clipboard *read* requests without replying.
    /// Used when the `allow_clipboard_read` setting is off: the request is
    /// silently denied (the app gets no response), but the queue is still
    /// cleared so it stays bounded across batches.
    pub fn drop_clipboard_reads(&self) {
        self.pending_clipboard_reads.lock().clear();
    }

    /// Take any pending `OSC 9` / `OSC 777` notifications. The GPUI thread
    /// drains these in the PTY event loop to surface native desktop
    /// notifications for background panes whose command finished or needs
    /// input while the user was elsewhere.
    pub fn take_pending_notifications(&self) -> Vec<super::TerminalNotification> {
        std::mem::take(&mut *self.pending_notifications.lock())
    }

    /// Active `OSC 9 ; 4` (ConEmu / Windows Terminal) progress report, or
    /// `None` when the running program isn't reporting progress (it never
    /// started one, or sent `st=0` to clear it). Read each render to drive a
    /// per-tab / per-pane progress indicator.
    pub fn progress(&self) -> Option<super::TerminalProgress> {
        *self.progress.lock()
    }

    /// Latest agent status reported via the agent-status OSC (`OSC 9001`), or
    /// `None` when no agent has reported one (or it was cleared). Read each
    /// render to drive the per-tab indicator and the sidebar "Agents" section.
    pub fn agent_status(&self) -> Option<okena_core::agent_status::AgentStatus> {
        self.agent_status.lock().clone()
    }

    /// Adopt the agent status a remote snapshot reports for this terminal.
    ///
    /// A client parses `OSC 9001` from the live byte stream, but a snapshot
    /// replays a *rendered grid* — the OSC that set the current status was
    /// consumed long before, so a client that connects (or reconnects) mid-run
    /// would otherwise show no agent until the next report, or keep showing a
    /// status the daemon has since cleared.
    ///
    /// Deliberately not the parser path: it neither queues a notification nor
    /// sets `remote_dirty` (this *is* remote state arriving, not local state to
    /// push back). A snapshot is **replayed** state, so notifying off it would
    /// re-raise the same bubble on every connect, reconnect, daemon restart and
    /// sleep/resume. The flip side is a real gap: the desktop notification is
    /// raised only by the client that parsed the transition live, so a
    /// transition that happened while disconnected notifies nowhere. Owning that
    /// edge properly means the daemon publishing an explicit agent-transition
    /// event over the bridge — which would also give mobile one. Not done here.
    ///
    /// Goes through `new_clamped` rather than storing the deserialized value
    /// directly: the caps are an invariant of the type, not of the parser, and
    /// this is a second entry point for a value that arrives over the wire.
    pub fn hydrate_agent_status(&self, status: Option<okena_core::agent_status::AgentStatus>) {
        *self.agent_status.lock() = status.map(|status| {
            okena_core::agent_status::AgentStatus::new_clamped(
                status.lifecycle,
                status.custom,
                status.labels,
            )
        });
    }

    /// Consume the one-shot "remote-visible state changed since last drain"
    /// edge. Returns true if anything marked it since the previous call, then
    /// resets it. The PTY event loop uses this to bump the remote
    /// `state_version` so remote / mobile clients re-fetch.
    pub fn take_remote_dirty(&self) -> bool {
        self.remote_dirty
            .swap(false, std::sync::atomic::Ordering::Relaxed)
    }

    /// The durable agent session captured for this pane (`agent` + `session_id`
    /// + optional `transcript_path`), or `None` if none has been reported.
    ///
    /// Unlike [`agent_status`](Self::agent_status) this is **sticky** — it
    /// survives `st=clear` — since it's the identity used for resume + transcript
    /// stats, persisted into `workspace.json` by the app layer.
    pub fn agent_session(&self) -> Option<okena_core::agent_session::AgentSession> {
        self.agent_session.lock().clone()
    }

    /// Native hook transport shares the OSC capture/merge rules. The caller
    /// persists immediately because an HTTP report need not produce PTY data.
    pub fn report_agent_session(&self, session: okena_core::agent_session::AgentSession) {
        if session.is_valid() {
            self.osc_sidecar.lock().report_agent_session(session);
        }
    }

    /// Drain every identity update, including successive sessions in a single PTY batch.
    pub fn take_pending_agent_sessions(&self) -> Vec<okena_core::agent_session::AgentSession> {
        std::mem::take(&mut *self.pending_agent_sessions.lock())
    }

    /// Whether the "agent session changed since last drain" edge is set, without
    /// consuming it.
    ///
    /// The persist path peeks first and only consumes once the session has
    /// actually been attributed to a project: attribution can fail (a hook or
    /// service terminal, or a pane inside a soft-close grace window, is not in
    /// any layout tree), and consuming there dropped the session permanently —
    /// agents re-send the same identity on every status, so nothing re-arms it.
    pub fn agent_session_dirty(&self) -> bool {
        self.agent_session_dirty
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Consume the one-shot "agent session changed since last drain" edge. The
    /// PTY event loop uses this to persist the new session into `workspace.json`.
    pub fn take_agent_session_dirty(&self) -> bool {
        self.agent_session_dirty
            .swap(false, std::sync::atomic::Ordering::Relaxed)
    }

    /// Push the active theme palette so the event listener can answer
    /// OSC 10/11/12/4 color queries with real theme colors. Called from the
    /// render loop on every frame; writes are cheap and uncontested.
    pub fn set_palette(&self, colors: okena_core::theme::ThemeColors) {
        *self.palette.lock() = Some(colors);
    }

    /// Return the OSC 8 hyperlink URI at the given visual cell, if any.
    /// `visual_row` is the on-screen row (0..screen_lines); scrolling is
    /// handled via `display_offset` so history cells work too.
    pub fn hyperlink_at(&self, col: usize, visual_row: i32) -> Option<String> {
        let term = self.term.lock();
        let scrollback = self.scrollback.lock();
        let view = HistoryView::new(&term, &scrollback);
        let buffer_row = visual_row - view.display_offset() as i32;
        let cell = view.cell(Point::new(Line(buffer_row), Column(col)));
        cell.hyperlink().map(|h| h.uri().to_owned())
    }

    /// Clear the bell notification flag (call when terminal receives focus)
    pub fn clear_bell(&self) {
        *self.has_bell.lock() = false;
        self.manual_unread
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }

    /// Raise the bell by hand — "mark as unread". Unlike a BEL from the shell
    /// this survives the render path's clear-on-focus (see `manual_unread`),
    /// so it sticks on the pane the user is currently looking at.
    pub fn mark_unread(&self) {
        *self.has_bell.lock() = true;
        self.manual_unread
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Toggle the manual unread mark. Returns the new state. Any bell counts as
    /// read here, so this also dismisses one the shell rang.
    pub fn toggle_unread(&self) -> bool {
        if self.has_bell() {
            self.clear_bell();
            false
        } else {
            self.mark_unread();
            true
        }
    }

    /// Whether the bell is currently held by a manual unread mark.
    pub fn is_manually_unread(&self) -> bool {
        self.manual_unread
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Drop the manual hold while keeping the bell lit (call when the pane
    /// loses focus). The mark has done its job — the next focus clears it.
    pub fn release_manual_unread(&self) {
        self.manual_unread
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }

    /// Consume the one-shot "bell rang since last drain" edge. Returns true if
    /// the terminal rang the bell since the previous call, then resets it. The
    /// PTY event loop uses this to raise a desktop notification exactly once
    /// per bell (distinct from `has_bell`, the sticky UI flag).
    pub fn take_pending_bell(&self) -> bool {
        self.bell_pending
            .swap(false, std::sync::atomic::Ordering::Relaxed)
    }

    /// Stamp the drained bell / notification edges with `now_ms` (Unix millis).
    /// Called by the daemon's PTY loop right after `take_pending_bell` /
    /// `take_pending_notifications`.
    pub fn record_attention(&self, bell: bool, notification: bool, now_ms: u64) {
        if bell {
            self.last_bell_at
                .store(now_ms, std::sync::atomic::Ordering::Relaxed);
        }
        if notification {
            self.last_notification_at
                .store(now_ms, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Unix millis of the last recorded bell and notification, if any.
    pub fn attention(&self) -> (Option<u64>, Option<u64>) {
        let load = |at: &std::sync::atomic::AtomicU64| {
            Some(at.load(std::sync::atomic::Ordering::Relaxed)).filter(|&ms| ms != 0)
        };
        (load(&self.last_bell_at), load(&self.last_notification_at))
    }

    /// Consume the one-shot "a command finished (OSC 133 ;D) since last drain"
    /// edge. Returns true if a command completed since the previous call, then
    /// resets it. The PTY event loop uses this to bump the owning project's
    /// activity timestamp once per finished command (drives the activity-sorted
    /// sidebar view). Shells without OSC 133 shell integration never raise it.
    pub fn take_pending_command_finished(&self) -> bool {
        self.command_finished_pending
            .swap(false, std::sync::atomic::Ordering::Relaxed)
    }

    /// Mark that this pane raised an OSC 9/777 desktop notification. Drives the
    /// pane's attention border until focus clears it. Set by the app when it
    /// actually fires a notification, so it inherits the user's settings and
    /// the focused-pane suppression. Mirrors the sticky `has_bell`.
    pub fn mark_notification(&self) {
        self.has_notification
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether this pane has an unseen OSC 9/777 notification (drives the border).
    pub fn has_notification(&self) -> bool {
        self.has_notification
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Clear the unseen-notification flag (call when the pane receives focus).
    pub fn clear_notification(&self) {
        self.has_notification
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }

    /// Get the initial working directory for this terminal
    pub fn initial_cwd(&self) -> &str {
        &self.initial_cwd
    }

    /// Get the working directory most recently reported by the shell via
    /// `OSC 7 ; file://host/path`. Returns `None` until the shell has emitted
    /// at least one such sequence.
    pub fn reported_cwd(&self) -> Option<String> {
        self.reported_cwd.lock().clone()
    }

    /// Best known working directory for the shell running in this terminal.
    /// Prefers the shell-reported cwd (OSC 7) and falls back to the directory
    /// the PTY was originally spawned in. Use this when resolving relative
    /// paths, opening "new tab here", or syncing sidebar selection.
    pub fn current_cwd(&self) -> String {
        self.reported_cwd
            .lock()
            .clone()
            .unwrap_or_else(|| self.initial_cwd.clone())
    }
}
