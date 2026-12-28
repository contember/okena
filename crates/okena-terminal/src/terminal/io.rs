use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::{LineDamageBounds, TermDamage, TermMode};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::modes::TerminalModeState;
use super::prompt_marks::advance_with_prompt_marks;
use super::{InputRepaintRequest, Terminal};

const INPUT_REPAINT_REQUEST_TTL: Duration = Duration::from_secs(5);

impl Terminal {
    /// Process output from PTY
    pub fn process_output(&self, data: &[u8]) {
        self.process_output_with_sequence(data, 0);
    }

    /// Process PTY output and atomically associate it with its broadcast order.
    pub fn process_output_with_sequence(&self, data: &[u8], sequence: u64) {
        let output_epoch =
            (!data.is_empty()).then(|| self.output_epoch.fetch_add(1, Ordering::AcqRel) + 1);
        let mut _slow = okena_core::timing::SlowGuard::with_detail(
            "Terminal::process_output",
            format!("{} bytes", data.len()),
        );
        let mut term = self.term.lock();
        let mut scrollback = self.scrollback.lock();
        let mut processor = self.processor.lock();
        let mut sidecar = self.osc_sidecar.lock();
        let mut prompt_sidecar = self.prompt_sidecar.lock();
        let mut prompt_tracker = self.prompt_tracker.lock();

        let modes_before = TerminalModeState::from_term_mode(term.mode());

        // OSC 7 / OSC 9 / XTVERSION observer runs on the full chunk in one
        // pass — it never needs cursor-accurate positioning.
        let content_activity = sidecar.advance(data) || processor.sync_bytes_count() != 0;

        // OSC 133 requires the main processor and the prompt sidecar to
        // advance in lockstep so we can snapshot the cursor at the exact
        // byte where each mark arrives. `advance_until_terminated` stops
        // the prompt sidecar at every OSC 133 so the main processor can
        // catch up before we read `grid.cursor.point`.
        let command_finished = advance_with_prompt_marks(
            &mut *term,
            &mut processor,
            &mut prompt_sidecar,
            &mut prompt_tracker,
            &mut scrollback,
            data,
        );
        if command_finished {
            self.command_finished_pending.store(true, Ordering::Relaxed);
        }

        let modes_after = TerminalModeState::from_term_mode(term.mode());

        // New output disengages the prompt-jump walker so the next
        // Above jump starts from the newest prompt again.
        *self.prompt_jump_index.lock() = None;
        *self.failed_jump_index.lock() = None;

        self.dirty.store(true, Ordering::Relaxed);
        self.content_generation.fetch_add(1, Ordering::Relaxed);
        // Keep the conservative repaint while sync output was already buffered
        // (it may be released now) or this chunk became buffered itself.
        if !content_activity && processor.sync_bytes_count() == 0 {
            self.non_content_output_generations
                .fetch_add(1, Ordering::Relaxed);
        }
        if sequence != 0 {
            self.processed_output_sequence
                .store(sequence, Ordering::Release);
        }
        if let Some(output_epoch) = output_epoch {
            self.processed_output_epoch
                .fetch_max(output_epoch, Ordering::Release);
        }
        *self.last_output_time.lock() = Instant::now();
        drop(prompt_tracker);
        drop(prompt_sidecar);
        drop(sidecar);
        drop(processor);
        drop(scrollback);
        drop(term);
        if modes_after != modes_before {
            self.transport
                .persist_terminal_modes(&self.terminal_id, modes_after);
        }
    }

    /// Enqueue output data for deferred processing.
    ///
    /// Used by the remote client's tokio reader thread so it never holds
    /// `term.lock()`. The pending data is drained and parsed on the GPUI
    /// thread just before rendering (see `with_content`).
    pub fn enqueue_output(&self, data: &[u8]) {
        let mut pending = self.pending_output.lock();
        pending.extend_from_slice(data);
        if !data.is_empty() {
            let output_epoch = self.output_epoch.fetch_add(1, Ordering::AcqRel) + 1;
            self.pending_output_epoch
                .store(output_epoch, Ordering::Release);
        }
        drop(pending);
        self.dirty.store(true, Ordering::Relaxed);
        *self.last_output_time.lock() = Instant::now();
    }

    /// Eagerly drain and parse any pending (enqueued) output on the GPUI thread.
    ///
    /// `with_content` parses pending bytes lazily, just before handing the grid
    /// to the renderer. That is too late for sibling/ancestor views that read
    /// derived state — the pane bell border (`TerminalPane::render`) and the
    /// sidebar bell/idle indicators read `has_bell()` / `is_waiting_for_input()`
    /// *before* the `TerminalContent` child drains. For local terminals the
    /// equivalent state is set eagerly in `process_output`; remote terminals only
    /// buffer via `enqueue_output`. The remote manager's activity pump calls this
    /// before emitting targeted pane/sidebar notifications, so derived state is
    /// current when the frame is built without per-pane polling. GPUI thread only.
    pub fn process_pending_output(&self) {
        self.drain_pending_output();
    }

    /// Whether the output parsed since the previous call rewrote one visible
    /// line in place, as a spinner or progress line does: nothing scrolled, the
    /// cursor ends where it was, and the same span of the same line changed as
    /// in the previous call, keeping its number of non-blank cells. Streamed
    /// text grows the span or that number, so it does not count. Resets the
    /// emulator's damage; nothing else reads it.
    pub fn take_single_line_rewrite(&self) -> bool {
        let mut term = self.term.lock();
        let cursor = term.grid().cursor.point;
        let display_offset = term.grid().display_offset();
        // `damage()` always marks the cursor cell, so a TUI that draws its
        // spinner elsewhere and parks the cursor would count two lines.
        let cursor_cell = LineDamageBounds::new(
            cursor.line.0.max(0) as usize + display_offset,
            cursor.column.0,
            cursor.column.0,
        );
        let changed = match term.damage() {
            TermDamage::Full => None,
            TermDamage::Partial(lines) => {
                let mut changed = lines.filter(|line| *line != cursor_cell);
                match (changed.next(), changed.next()) {
                    (line, None) => Some(line),
                    _ => None,
                }
            }
        };
        // An erase-line damages the whole row whatever it holds, so the span
        // alone can't tell a spinner from text streamed into a redrawn row.
        let rewrite = changed.map(|line| {
            let line = line.map(|line| {
                let row = &term.grid()[Line(line.line.saturating_sub(display_offset) as i32)];
                let non_blank = (0..term.columns())
                    .filter(|column| row[Column(*column)].c != ' ')
                    .count();
                (line, non_blank)
            });
            (cursor, line)
        });
        term.reset_damage();
        let mut previous = self.previous_rewrite.lock();
        let single_line = rewrite.is_some() && *previous == rewrite;
        *previous = rewrite;
        single_line
    }

    /// Drain all pending output and feed it into the terminal emulator.
    ///
    /// Called automatically by `with_content` before rendering.
    pub(super) fn drain_pending_output(&self) {
        let (data, output_epoch) = {
            let mut pending = self.pending_output.lock();
            if pending.is_empty() {
                return;
            }
            let output_epoch = self.pending_output_epoch.load(Ordering::Acquire);
            (std::mem::take(&mut *pending), output_epoch)
        };
        let _slow = okena_core::timing::SlowGuard::with_detail(
            "Terminal::drain_pending_output",
            format!("{} bytes", data.len()),
        );
        let mut term = self.term.lock();
        let mut scrollback = self.scrollback.lock();
        let mut processor = self.processor.lock();
        let mut sidecar = self.osc_sidecar.lock();
        let mut prompt_sidecar = self.prompt_sidecar.lock();
        let mut prompt_tracker = self.prompt_tracker.lock();

        let content_activity = sidecar.advance(&data) || processor.sync_bytes_count() != 0;
        let command_finished = advance_with_prompt_marks(
            &mut *term,
            &mut processor,
            &mut prompt_sidecar,
            &mut prompt_tracker,
            &mut scrollback,
            &data,
        );
        if command_finished {
            self.command_finished_pending.store(true, Ordering::Relaxed);
        }
        self.content_generation.fetch_add(1, Ordering::Relaxed);
        // Keep the conservative repaint while sync output was already buffered
        // (it may be released now) or this chunk became buffered itself.
        if !content_activity && processor.sync_bytes_count() == 0 {
            self.non_content_output_generations
                .fetch_add(1, Ordering::Relaxed);
        }
        self.processed_output_epoch
            .fetch_max(output_epoch, Ordering::Release);
    }

    /// Check if terminal has pending changes (and clear the flag).
    /// Used by PTY event loop for direct content pane notification.
    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::Relaxed)
    }

    /// Get the current content generation counter.
    pub fn content_generation(&self) -> u64 {
        self.content_generation.load(Ordering::Relaxed)
    }

    /// Generation for activity-driven content presentation. Unlike the activity
    /// counter, title-only output does not advance it. Read only on the owning
    /// reactor thread, never concurrently with parsing. Resize/scroll changes
    /// still count, and every other parsed command is conservatively included.
    pub fn content_repaint_generation(&self) -> u64 {
        self.content_generation()
            .wrapping_sub(self.non_content_output_generations.load(Ordering::Relaxed))
    }

    fn mark_user_input(&self, has_payload: bool) {
        self.had_user_input.store(true, Ordering::Relaxed);
        if !has_payload {
            return;
        }

        // Synchronize with remote enqueue so output already buffered before the
        // input cannot consume this request. The next enqueue receives this epoch.
        let after_output_epoch = {
            let _pending = self.pending_output.lock();
            self.output_epoch.load(Ordering::Acquire).saturating_add(1)
        };
        *self.input_repaint_request.lock() = Some(InputRepaintRequest {
            after_output_epoch,
            expires_at: Instant::now() + INPUT_REPAINT_REQUEST_TTL,
        });
    }

    /// Plain Enter is always CR, under the kitty keyboard protocol too. Not called
    /// for a bracketed paste, where a newline is text.
    fn mark_submitted(&self, data: &[u8]) {
        if data.contains(&b'\r') {
            self.submitted_input.store(true, Ordering::Relaxed);
        }
    }

    /// Consume the one-shot request once parsed output crosses the output epoch
    /// captured immediately before user input reached the transport.
    pub fn take_input_repaint_request(&self) -> bool {
        self.take_input_repaint_request_at(Instant::now())
    }

    pub(crate) fn take_input_repaint_request_at(&self, now: Instant) -> bool {
        let processed_output_epoch = self.processed_output_epoch.load(Ordering::Acquire);
        let mut request = self.input_repaint_request.lock();
        let Some(current) = *request else {
            return false;
        };
        if now >= current.expires_at {
            *request = None;
            return false;
        }
        if processed_output_epoch < current.after_output_epoch {
            return false;
        }
        *request = None;
        true
    }

    /// Send input to the PTY
    /// Automatically scrolls to bottom if scrolled into history
    pub fn send_input(&self, input: &str) {
        self.send_input_inner(input, None);
    }

    /// Send text input and associate latency samples with its originating viewer.
    pub fn send_input_from_viewer(&self, input: &str, viewer: u64) {
        self.send_input_inner(input, Some(viewer));
    }

    fn send_input_inner(&self, input: &str, viewer: Option<u64>) {
        self.mark_user_input(!input.is_empty());
        self.mark_submitted(input.as_bytes());
        self.scroll_to_bottom();
        if let Some(viewer) = viewer {
            okena_core::latency_probe::client_start(&self.terminal_id, viewer, input.as_bytes());
        }
        self.transport
            .send_input(&self.terminal_id, input.as_bytes());
    }

    /// Send pasted text to the PTY, wrapping in bracketed paste sequences if the
    /// terminal application has enabled bracketed paste mode (DECSET 2004).
    /// This prevents shells from executing each line of a multi-line paste individually.
    pub fn send_paste(&self, text: &str) {
        self.mark_user_input(!text.is_empty());
        self.scroll_to_bottom();

        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        if bracketed {
            self.write_bracketed_paste(text);
        } else {
            // No bracketed paste mode: convert all newlines to CR so each line lands
            // as Enter for the shell. (Multi-line content will execute line-by-line.)
            let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
            self.mark_submitted(normalized.as_bytes());
            self.transport
                .send_input(&self.terminal_id, normalized.as_bytes());
        }
    }

    /// Send text wrapped in bracketed-paste sequences regardless of whether the
    /// receiving program enabled DECSET 2004. Used by programmatic-paste paths
    /// (e.g. "Send to Terminal") where the alacritty-tracked mode flag is
    /// unreliable: multiplexers, prompt frameworks that toggle the mode, and
    /// fresh terminals where the shell hasn't sent its startup sequence yet all
    /// cause `BRACKETED_PASTE` to read false even when the receiver supports it.
    /// Receivers that don't support bracketed paste will see the bracket bytes
    /// as literal text — annoying but recoverable, vs. multi-line content
    /// executing each line as a separate command.
    pub fn send_paste_force_bracketed(&self, text: &str) {
        self.mark_user_input(!text.is_empty());
        self.scroll_to_bottom();
        self.write_bracketed_paste(text);
    }

    /// Common bracketed-paste byte assembly for both `send_paste` (when mode is
    /// active) and `send_paste_force_bracketed` (always).
    fn write_bracketed_paste(&self, text: &str) {
        // Inside a bracketed paste, newlines should land as literal LF — readers
        // (zsh's zle, Claude/Codex TUIs, etc.) treat the content as one paste and
        // CR would be misread as Enter, prematurely submitting the line/prompt.
        let normalized = text.replace("\r\n", "\n");
        // Strip any embedded paste markers so callers can't smuggle an early
        // `\x1b[201~` and break out into raw input.
        let sanitized = normalized.replace("\x1b[200~", "").replace("\x1b[201~", "");
        let mut buf = Vec::with_capacity(sanitized.len() + 12);
        buf.extend_from_slice(b"\x1b[200~");
        buf.extend_from_slice(sanitized.as_bytes());
        buf.extend_from_slice(b"\x1b[201~");
        self.transport.send_input(&self.terminal_id, &buf);
    }

    /// Send raw bytes to the PTY
    /// Automatically scrolls to bottom if scrolled into history
    pub fn send_bytes(&self, data: &[u8]) {
        self.send_bytes_inner(data, None);
    }

    /// Send raw input and associate latency samples with its originating viewer.
    pub fn send_bytes_from_viewer(&self, data: &[u8], viewer: u64) {
        self.send_bytes_inner(data, Some(viewer));
    }

    fn send_bytes_inner(&self, data: &[u8], viewer: Option<u64>) {
        self.mark_user_input(!data.is_empty());
        self.mark_submitted(data);
        self.scroll_to_bottom();
        if let Some(viewer) = viewer {
            okena_core::latency_probe::client_start(&self.terminal_id, viewer, data);
        }
        self.transport.send_input(&self.terminal_id, data);
    }

    /// Send a named special key (Esc / Tab / Shift+Tab) the way the running app
    /// expects, honoring app-cursor and kitty-keyboard modes.
    ///
    /// These keys are delivered via dedicated GPUI actions (so they take part
    /// in context routing — e.g. Esc closes search in the search bar but goes
    /// to the PTY here) instead of the raw `on_key_down` path, so they bypass
    /// the encoder unless routed back through it here. Reusing `key_to_bytes`
    /// keeps them in lockstep with normal key handling (notably the kitty
    /// `CSI u` disambiguation: `Esc` → `CSI 27 u`, `Shift+Tab` → `CSI 9 ; 2 u`).
    fn send_named_key(&self, key: &str, shift: bool) {
        let event = crate::input::KeyEvent {
            key: key.to_string(),
            key_char: None,
            modifiers: crate::input::KeyModifiers {
                shift,
                ..Default::default()
            },
        };
        let options = crate::input::KeyEncodeOptions {
            app_cursor_mode: self.is_app_cursor_mode(),
            kitty: self.kitty_keyboard_flags(),
            // Esc / Tab / Shift+Tab never carry Alt, so Option-as-Meta cannot apply.
            option_as_meta: false,
        };
        if let Some(bytes) = crate::input::key_to_bytes(&event, options) {
            self.send_bytes(&bytes);
        }
    }

    /// Send the Escape key (kitty-aware: `CSI 27 u` in disambiguate mode).
    pub fn send_escape(&self) {
        self.send_named_key("escape", false);
    }

    /// Send the Tab key (plain `\t`; unchanged by kitty level 1).
    pub fn send_tab(&self) {
        self.send_named_key("tab", false);
    }

    /// Send Shift+Tab / backtab (kitty-aware: `CSI 9 ; 2 u` in disambiguate mode).
    pub fn send_backtab(&self) {
        self.send_named_key("tab", true);
    }

    /// Clear the terminal screen by sending the clear sequence
    pub fn clear(&self) {
        // Send ANSI escape sequence to clear screen and move cursor to home
        // \x1b[2J = clear entire screen
        // \x1b[H = move cursor to home position (0,0)
        self.transport
            .send_input(&self.terminal_id, b"\x1b[2J\x1b[H");
        self.scroll_to_bottom();
    }
}
