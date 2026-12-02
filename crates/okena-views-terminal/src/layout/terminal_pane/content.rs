//! Terminal content component.

use crate::elements::terminal_element::{
    LinkKind, SearchMatch, TerminalElement, TerminalRenderCache,
    deregister_resize_viewer as deregister_shared_resize_viewer, next_resize_viewer_id,
};
use crate::layout::navigation::register_pane_bounds;
use gpui::*;
use okena_files::theme::theme;
use okena_terminal::terminal::Terminal;
use okena_ui::color_utils::tint_color;
use okena_workspace::request_broker::RequestBroker;
use okena_workspace::state::{WindowId, Workspace};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::scrollbar::Scrollbar;
use super::url_detector::{HyperlinkTarget, UrlDetector, classify_hyperlink};

/// Events emitted by terminal content.
pub enum TerminalContentEvent {
    RequestContextMenu {
        position: Point<Pixels>,
        has_selection: bool,
        link_url: Option<String>,
    },
}

/// Terminal content view handling display and mouse interactions.
pub struct TerminalContent {
    terminal: Option<Arc<Terminal>>,
    last_activity_repaint_generation: Option<u64>,
    resize_viewer_id: u64,
    render_cache: Arc<parking_lot::Mutex<TerminalRenderCache>>,
    focus_handle: FocusHandle,
    window_activation_subscription: Option<Subscription>,
    url_detector: UrlDetector,
    scrollbar: Entity<Scrollbar>,
    is_selecting: bool,
    element_bounds: Option<Bounds<Pixels>>,
    last_click: Option<(Instant, usize, i32)>,
    click_count: u8,
    cursor_visible: bool,
    search_matches: Arc<Vec<SearchMatch>>,
    search_current_index: Option<usize>,
    project_id: String,
    layout_path: Vec<usize>,
    window_id: Option<WindowId>,
    workspace: Entity<Workspace>,
    request_broker: Entity<RequestBroker>,
    scroll_accumulator: f32,
    /// True while we're in the inertial "momentum" tail after a trackpad scroll
    /// gesture was released. On macOS the OS keeps emitting scroll-wheel events
    /// as a flick coasts, but GPUI drops the momentum phase and reports them as
    /// plain `TouchPhase::Moved` — so we reconstruct the gesture boundary here:
    /// set on `Ended`, cleared on the next `Started`. Used to reject Control-zoom
    /// during momentum so a fast scroll that coasts into an accidental Control
    /// press can't resize the font (see the `on_scroll` handler).
    in_scroll_inertia: bool,
    mouse_down_cell: Option<(usize, i32)>,
    forwarded_button: Option<(u8, u8)>,
    /// A left press held back under `drag_selects_in_mouse_mode`: `(mods, col, row)`.
    /// Moving off the cell turns it into our selection; releasing on it forwards
    /// the click to the app.
    pending_click_forward: Option<(u8, usize, i32)>,
    /// Runs while a drag-selection is active, scrolling the viewport when the
    /// pointer is held past the top/bottom edge so selection can extend beyond
    /// the visible area (issue #132).
    autoscroll_task: Option<Task<()>>,
}

impl TerminalContent {
    pub fn new(
        focus_handle: FocusHandle,
        window_id: Option<WindowId>,
        project_id: String,
        layout_path: Vec<usize>,
        workspace: Entity<Workspace>,
        request_broker: Entity<RequestBroker>,
        cx: &mut Context<Self>,
    ) -> Self {
        let scrollbar = cx.new(Scrollbar::new);
        cx.observe(&scrollbar, |_, _, cx| cx.notify()).detach();

        Self {
            terminal: None,
            last_activity_repaint_generation: None,
            resize_viewer_id: next_resize_viewer_id(),
            render_cache: Arc::new(parking_lot::Mutex::new(TerminalRenderCache::default())),
            focus_handle,
            window_activation_subscription: None,
            url_detector: UrlDetector::new(),
            scrollbar,
            is_selecting: false,
            element_bounds: None,
            last_click: None,
            click_count: 0,
            cursor_visible: true,
            search_matches: Arc::new(Vec::new()),
            search_current_index: None,
            project_id,
            layout_path,
            window_id,
            workspace,
            request_broker,
            scroll_accumulator: 0.0,
            in_scroll_inertia: false,
            mouse_down_cell: None,
            forwarded_button: None,
            pending_click_forward: None,
            autoscroll_task: None,
        }
    }

    /// The Okena window this pane renders in; `None` outside a window's layout.
    pub fn window_id(&self) -> Option<WindowId> {
        self.window_id
    }

    /// Check before pacer admission so unchanged panes do not consume a frame
    /// slot. The generation is recorded only after admission, keeping deferred
    /// content eligible even when title-only output arrives in the meantime.
    pub fn needs_activity_repaint(&self) -> bool {
        self.terminal.as_ref().is_none_or(|terminal| {
            self.last_activity_repaint_generation != Some(terminal.content_repaint_generation())
        })
    }

    /// Present the latest parsed terminal state. Calls are already coalesced by
    /// the app-wide activity frame, so visible non-key windows stay live without
    /// each terminal stream driving an independent repaint clock.
    pub fn request_activity_repaint(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some(terminal) = &self.terminal {
            let generation = terminal.content_repaint_generation();
            if self.last_activity_repaint_generation == Some(generation) {
                return false;
            }
            self.last_activity_repaint_generation = Some(generation);
            okena_core::latency_probe::client_notify_requested(
                &terminal.terminal_id,
                self.resize_viewer_id,
            );
        }
        cx.notify();
        true
    }

    fn bind_window_activation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.window_activation_subscription.is_some() {
            return;
        }

        let subscription = cx.observe_window_activation(window, |this, window, cx| {
            // A GPUI focus handle remains focused when its OS window deactivates.
            // Keep the notification-suppression reporter aligned with the exact
            // key window.
            if let Some(ref terminal) = this.terminal {
                terminal.update_focus_reporter(
                    this.resize_viewer_id,
                    window.is_window_active() && this.focus_handle.is_focused(window),
                );
            }

            // Activation changes update focused styling immediately.
            cx.notify();
        });
        self.window_activation_subscription = Some(subscription);
    }

    fn mouse_modifier_bits(m: &Modifiers) -> u8 {
        let mut bits = 0u8;
        if m.shift {
            bits |= 4;
        }
        if m.alt {
            bits |= 8;
        }
        if m.control {
            bits |= 16;
        }
        bits
    }

    /// Forward a button press to the PTY if the app has mouse mode enabled.
    /// `button_code` is 0=left, 1=middle, 2=right. Returns true if forwarded.
    fn try_forward_mouse_press(
        &mut self,
        button_code: u8,
        event_position: Point<Pixels>,
        modifiers: &Modifiers,
        cx: &App,
    ) -> bool {
        let Some(terminal) = self.terminal.as_ref() else {
            return false;
        };
        if !terminal.is_mouse_mode() {
            return false;
        }
        // Shift bypasses mouse reporting so users can still select text
        // in apps like nano/tmux that capture mouse. Matches xterm/iTerm2/WezTerm.
        if modifiers.shift {
            return false;
        }
        let settings = crate::terminal_view_settings(cx);
        // Right-click belongs to our context menu. Agent TUIs hold the mouse
        // grabbed for as long as they run, which would otherwise swallow the
        // menu outright. Matches GNOME Terminal / iTerm2 / WezTerm.
        if button_code == 2 && settings.right_click_opens_menu {
            return false;
        }
        // The second and third click of a gesture select a word/line here rather
        // than reaching the app, which already got the first click.
        if button_code == 0 && self.click_count >= 2 && settings.double_click_selects_in_mouse_mode
        {
            return false;
        }
        let Some((col, row, _)) = self.pixel_to_cell(event_position) else {
            return false;
        };
        let mods = Self::mouse_modifier_bits(modifiers);
        // Hold a left press back until it is clear whether this is a click or a
        // drag: a drag becomes our selection, a click is forwarded on release.
        // Returning false lets the normal selection path start meanwhile.
        if button_code == 0 && settings.drag_selects_in_mouse_mode {
            self.pending_click_forward = Some((mods, col, row));
            return false;
        }
        terminal.send_mouse_button(button_code, true, col, row as usize, mods);
        self.forwarded_button = Some((button_code, mods));
        self.mouse_down_cell = None;
        self.is_selecting = false;
        true
    }

    /// Forward a button release to the PTY if that button's press was forwarded.
    /// Returns true if a release was sent (or the forwarded state was cleared).
    fn try_forward_mouse_release(
        &mut self,
        button_code: u8,
        event_position: Point<Pixels>,
        modifiers: &Modifiers,
    ) -> bool {
        let Some((forwarded, _)) = self.forwarded_button else {
            return false;
        };
        if forwarded != button_code {
            return false;
        }
        if let Some(terminal) = self.terminal.as_ref()
            && let Some((col, row, _)) = self.pixel_to_cell(event_position)
        {
            let mods = Self::mouse_modifier_bits(modifiers);
            terminal.send_mouse_button(button_code, false, col, row as usize, mods);
        }
        self.forwarded_button = None;
        self.mouse_down_cell = None;
        true
    }

    pub fn set_terminal(&mut self, terminal: Option<Arc<Terminal>>, cx: &mut Context<Self>) {
        if !matches!((&self.terminal, &terminal), (Some(old), Some(new)) if Arc::ptr_eq(old, new)) {
            self.last_activity_repaint_generation = None;
        }
        if let Some(old_terminal) = self.terminal.as_ref() {
            let next_id = terminal
                .as_ref()
                .map(|terminal| terminal.terminal_id.as_str());
            if next_id != Some(old_terminal.terminal_id.as_str()) {
                deregister_shared_resize_viewer(&old_terminal.terminal_id, self.resize_viewer_id);
                old_terminal.remove_focus_reporter(self.resize_viewer_id);
            }
        }
        self.terminal = terminal.clone();
        self.render_cache.lock().invalidate();
        self.scrollbar.update(cx, |scrollbar, _| {
            scrollbar.set_terminal(terminal);
        });
    }

    pub(crate) fn deregister_resize_viewer(&mut self) {
        if let Some(terminal) = self.terminal.as_ref() {
            deregister_shared_resize_viewer(&terminal.terminal_id, self.resize_viewer_id);
        }
    }

    fn deregister_focus_reporter(&mut self) {
        if let Some(terminal) = self.terminal.as_ref() {
            terminal.remove_focus_reporter(self.resize_viewer_id);
        }
    }

    pub fn set_cursor_visible(&mut self, visible: bool) {
        self.cursor_visible = visible;
    }

    pub fn set_search_highlights(
        &mut self,
        matches: Arc<Vec<SearchMatch>>,
        current_index: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        self.search_matches = matches;
        self.search_current_index = current_index;
        cx.notify();
    }

    pub fn mark_scroll_activity(&mut self, cx: &mut Context<Self>) {
        self.scrollbar.update(cx, |scrollbar, cx| {
            scrollbar.mark_activity(cx);
        });
    }

    /// Keyboard page scroll behind the `ScrollUp` / `ScrollDown` actions.
    pub fn scroll_by_page(&mut self, up: bool, cx: &mut Context<Self>) {
        let Some(terminal) = self.terminal.clone() else {
            return;
        };
        let Ok(lines) = i32::try_from(terminal.screen_lines()) else {
            return;
        };
        if lines <= 0 {
            return;
        }
        if up {
            terminal.scroll_up(lines);
        } else {
            terminal.scroll_down(lines);
        }
        self.mark_scroll_activity(cx);
        cx.notify();
    }

    pub fn handle_scroll(
        &mut self,
        delta: f32,
        position: Point<Pixels>,
        shift: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(ref terminal) = self.terminal {
            let (cell_width, cell_height) = terminal.cell_dimensions();

            if terminal.is_mouse_mode() && !shift {
                self.scroll_accumulator += delta;
                let lines = (self.scroll_accumulator / cell_height) as i32;
                if lines != 0 {
                    self.scroll_accumulator -= lines as f32 * cell_height;
                    let (col, row) = self.pixel_to_cell_raw(position, cell_width, cell_height);
                    let button = if lines > 0 { 64u8 } else { 65u8 };
                    terminal.send_mouse_scroll(button, col, row, lines.unsigned_abs() as usize);
                }
            } else {
                self.scroll_accumulator += delta;
                let lines = (self.scroll_accumulator / cell_height) as i32;
                if lines != 0 {
                    self.scroll_accumulator -= lines as f32 * cell_height;
                    if lines > 0 {
                        terminal.scroll_up(lines);
                    } else {
                        terminal.scroll_down(-lines);
                    }
                }
            }
            self.mark_scroll_activity(cx);
            cx.notify();
        }
    }

    pub fn update_scrollbar_drag(&mut self, y: f32, cx: &mut Context<Self>) {
        if let Some(bounds) = self.element_bounds {
            let content_height = f32::from(bounds.size.height);
            self.scrollbar.update(cx, |scrollbar, cx| {
                scrollbar.update_drag(y, content_height, cx);
            });
        }
    }

    pub fn end_scrollbar_drag(&mut self, cx: &mut Context<Self>) {
        self.scrollbar.update(cx, |scrollbar, cx| {
            scrollbar.end_drag(cx);
        });
    }

    const TERMINAL_PADDING: f32 = 4.0;

    fn pixel_to_cell(
        &self,
        pos: Point<Pixels>,
    ) -> Option<(usize, i32, alacritty_terminal::index::Side)> {
        let bounds = self.element_bounds?;
        let terminal = self.terminal.as_ref()?;
        let (cell_width, cell_height) = terminal.cell_dimensions();

        let x = (f32::from(pos.x) - f32::from(bounds.origin.x) - Self::TERMINAL_PADDING).max(0.0);
        let y = (f32::from(pos.y) - f32::from(bounds.origin.y) - Self::TERMINAL_PADDING).max(0.0);

        let col_exact = x / cell_width;
        let col = col_exact.floor() as usize;
        let row = (y / cell_height).floor() as i32;

        let size = terminal.resize_state.lock();
        let col = col.min(size.size.cols.saturating_sub(1) as usize);
        let row = row.min(size.size.rows.saturating_sub(1) as i32);

        let side = if col_exact.fract() < 0.5 {
            alacritty_terminal::index::Side::Left
        } else {
            alacritty_terminal::index::Side::Right
        };

        Some((col, row, side))
    }

    /// Window position to anchor a popup over the current selection: the start
    /// column of the selection, just below its last line. Rows above the
    /// viewport (scrolled-back selections) clamp to the top.
    pub fn selection_anchor(&self) -> Option<Point<Pixels>> {
        let bounds = self.element_bounds?;
        let terminal = self.terminal.as_ref()?;
        let ((start_col, _), (_, end_row)) = terminal.selection_bounds()?;
        let (cell_width, cell_height) = terminal.cell_dimensions();
        let x = f32::from(bounds.origin.x) + Self::TERMINAL_PADDING + start_col as f32 * cell_width;
        let y = f32::from(bounds.origin.y)
            + Self::TERMINAL_PADDING
            + (end_row.max(0) + 1) as f32 * cell_height;
        Some(point(px(x), px(y)))
    }

    fn pixel_to_cell_raw(
        &self,
        pos: Point<Pixels>,
        cell_width: f32,
        cell_height: f32,
    ) -> (usize, usize) {
        if let Some(bounds) = self.element_bounds {
            let x = (f32::from(pos.x) - f32::from(bounds.origin.x)).max(0.0);
            let y = (f32::from(pos.y) - f32::from(bounds.origin.y)).max(0.0);
            ((x / cell_width) as usize, (y / cell_height) as usize)
        } else {
            (0, 0)
        }
    }

    fn request_file_viewer(
        &self,
        path: &str,
        line: Option<u32>,
        column: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        let Some(terminal_id) = self
            .terminal
            .as_ref()
            .map(|terminal| terminal.terminal_id.clone())
        else {
            return;
        };
        let path = terminal_file_request_path(path, line);
        self.request_broker.update(cx, |broker, cx| {
            broker.push_overlay_request(
                okena_workspace::requests::OverlayRequest::Project(
                    okena_workspace::requests::ProjectOverlay {
                        project_id: self.project_id.clone(),
                        kind: okena_workspace::requests::ProjectOverlayKind::TerminalPathViewer {
                            terminal_id,
                            path,
                            line,
                            column,
                        },
                    },
                ),
                cx,
            );
        });
    }

    fn handle_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);

        let Some((col, row, side)) = self.pixel_to_cell(event.position) else {
            return;
        };
        self.mouse_down_cell = Some((col, row));

        if event.modifiers.platform || event.modifiers.control {
            if let Some(uri) = self
                .terminal
                .as_ref()
                .and_then(|t| t.hyperlink_at(col, row))
            {
                match classify_hyperlink(&uri) {
                    HyperlinkTarget::Url => UrlDetector::open_url(&uri),
                    HyperlinkTarget::Path {
                        path,
                        line: file_line,
                        col: file_col,
                    } => self.request_file_viewer(&path, file_line, file_col, cx),
                }
                self.mouse_down_cell = None;
                return;
            }
            if let Some(url_match) = self.url_detector.find_at(col, row) {
                match &url_match.kind {
                    LinkKind::Url => {
                        if url_match.url.starts_with("file://") {
                            self.request_file_viewer(&url_match.url, None, None, cx);
                        } else {
                            UrlDetector::open_url(&url_match.url);
                        }
                    }
                    LinkKind::FilePath { line, col } => {
                        self.request_file_viewer(&url_match.url, *line, *col, cx);
                    }
                }
                self.mouse_down_cell = None;
                return;
            }
        }

        // Count the click before the forward gate. A forwarded press used to
        // return early, leaving `last_click` untouched — so in a mouse-grabbing
        // app every click looked like the first and a double-click could never
        // register.
        let now = Instant::now();

        let click_count = if let Some((last_time, last_col, last_row)) = self.last_click {
            let elapsed = now.duration_since(last_time).as_millis();
            let same_position =
                (col as i32 - last_col as i32).abs() <= 1 && (row - last_row).abs() <= 0;
            if elapsed < 400 && same_position {
                if self.click_count >= 3 {
                    1
                } else {
                    self.click_count + 1
                }
            } else {
                1
            }
        } else {
            1
        };

        self.last_click = Some((now, col, row));
        self.click_count = click_count;

        if self.try_forward_mouse_press(0, event.position, &event.modifiers, cx) {
            cx.notify();
            return;
        }

        let Some(terminal) = self.terminal.as_ref() else {
            return;
        };
        terminal.clear_selection();

        match click_count {
            2 => {
                terminal.start_word_selection(col, row);
                self.is_selecting = false;
            }
            3 => {
                terminal.start_line_selection(col, row);
                self.is_selecting = false;
            }
            _ => {
                terminal.start_selection(col, row, side);
                self.is_selecting = true;
            }
        }
        if self.is_selecting {
            self.start_autoscroll(window, cx);
        }
        cx.notify();
    }

    /// Spawn the drag-selection auto-scroll loop. It keeps the viewport
    /// scrolling toward the pointer while the user holds the mouse past the
    /// terminal's top/bottom edge — including when the pointer leaves the
    /// element entirely, where `on_mouse_move` no longer fires (issue #132).
    fn start_autoscroll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.autoscroll_task = Some(cx.spawn_in(window, async move |this, cx| {
            let interval = Duration::from_millis(33);
            loop {
                smol::Timer::after(interval).await;
                match this.update_in(cx, |this, window, cx| this.autoscroll_tick(window, cx)) {
                    Ok(true) => {}
                    _ => break,
                }
            }
        }));
    }

    /// One tick of the auto-scroll loop. Returns `false` to stop the loop.
    /// Scrolls (and extends the selection) only while the pointer is past an
    /// edge; the in-bounds case is already handled by `handle_mouse_move`.
    fn autoscroll_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.is_selecting {
            return false;
        }
        let Some(bounds) = self.element_bounds else {
            return false;
        };
        let Some(terminal) = self.terminal.clone() else {
            return false;
        };

        let position = window.mouse_position();
        let (_cell_width, cell_height) = terminal.cell_dimensions();

        let top = f32::from(bounds.origin.y) + Self::TERMINAL_PADDING;
        let bottom =
            f32::from(bounds.origin.y) + f32::from(bounds.size.height) - Self::TERMINAL_PADDING;
        let y = f32::from(position.y);

        let lines = autoscroll_lines(y, top, bottom, cell_height);
        if lines == 0 {
            return true;
        }

        if lines > 0 {
            terminal.scroll_up(lines);
        } else if lines < 0 {
            terminal.scroll_down(-lines);
        }

        if let Some((col, row, side)) = self.pixel_to_cell(position) {
            terminal.update_selection(col, row, side);
        }
        self.mark_scroll_activity(cx);
        cx.notify();
        true
    }

    fn handle_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if let Some((col, row, _side)) = self.pixel_to_cell(event.position) {
            if self.url_detector.update_hover(col, row) {
                cx.notify();
            }
        } else if self.url_detector.clear_hover() {
            cx.notify();
        }

        // Leaving the press cell settles the held-back left press as a drag:
        // the app never sees it and the selection below takes over.
        if let Some((_, press_col, press_row)) = self.pending_click_forward
            && let Some((col, row, _side)) = self.pixel_to_cell(event.position)
            && (col != press_col || row != press_row)
        {
            self.pending_click_forward = None;
        }

        if let Some((button, mods)) = self.forwarded_button {
            if let Some(ref terminal) = self.terminal
                && terminal.supports_mouse_drag()
                && let Some((col, row, _side)) = self.pixel_to_cell(event.position)
            {
                terminal.send_mouse_drag(button, col, row as usize, mods);
            }
            return;
        }

        if self.is_selecting {
            if event.pressed_button != Some(MouseButton::Left) {
                if let Some(ref terminal) = self.terminal {
                    terminal.end_selection();
                    if !terminal.has_selection()
                        || terminal
                            .get_selected_text()
                            .map(|s| s.is_empty())
                            .unwrap_or(true)
                    {
                        terminal.clear_selection();
                    }
                }
                self.is_selecting = false;
                cx.notify();
                return;
            }

            if let Some(ref terminal) = self.terminal
                && let Some((col, row, side)) = self.pixel_to_cell(event.position)
            {
                terminal.update_selection(col, row, side);
                cx.notify();
            }
        }
    }

    fn handle_mouse_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        // Released without moving off the cell, so it was a click after all —
        // hand the app the press and release it never got.
        if let Some((mods, col, row)) = self.pending_click_forward.take() {
            if let Some(terminal) = self.terminal.as_ref() {
                terminal.send_mouse_button(0, true, col, row as usize, mods);
                terminal.send_mouse_button(0, false, col, row as usize, mods);
                terminal.clear_selection();
            }
            self.is_selecting = false;
            self.mouse_down_cell = None;
            cx.notify();
            return;
        }

        if self.try_forward_mouse_release(0, event.position, &event.modifiers) {
            cx.notify();
            return;
        }

        if self.is_selecting
            && let Some(ref terminal) = self.terminal
        {
            terminal.end_selection();
            self.is_selecting = false;

            let empty_selection = !terminal.has_selection()
                || terminal
                    .get_selected_text()
                    .map(|s| s.is_empty())
                    .unwrap_or(true);

            if empty_selection {
                terminal.clear_selection();

                // Click-to-cursor: on a clean single click (no drag), move cursor
                if self.click_count == 1
                    && let Some((col, row)) = self.mouse_down_cell.take()
                    && !terminal.is_mouse_mode()
                    && !terminal.is_alt_screen()
                    && terminal.can_rewrite_shell_input()
                {
                    terminal.move_cursor_to_click(col, row);
                }
            }
            cx.notify();
        }

        // Sync any non-empty selection to PRIMARY so middle-click paste works
        // for drag, double-click (word), and triple-click (line) selections.
        #[cfg(target_os = "linux")]
        if let Some(ref terminal) = self.terminal
            && let Some(text) = terminal.get_selected_text()
            && !text.is_empty()
        {
            cx.write_to_primary(ClipboardItem::new_string(text));
        }

        self.mouse_down_cell = None;
    }
}

impl Render for TerminalContent {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.bind_window_activation(window, cx);

        let t = theme(cx);
        let is_focused = window.is_window_active() && self.focus_handle.is_focused(window);

        if let Some(ref terminal) = self.terminal {
            terminal.update_focus_reporter(self.resize_viewer_id, is_focused);
        }

        if let Some(ref terminal) = self.terminal {
            terminal.set_palette(t);
            for text in terminal.take_pending_clipboard_writes() {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
        }

        let base_bg = if is_focused {
            t.term_background
        } else {
            t.term_background_unfocused
        };

        let settings = crate::terminal_view_settings(cx);
        let bg_tint = if settings.color_tinted_background {
            let ws = self.workspace.read(cx);
            ws.project(&self.project_id).and_then(|p| {
                let color = okena_ui::board::status_color(p.status.as_deref(), cx)
                    .unwrap_or_else(|| ws.effective_folder_color(p));
                if color != okena_core::theme::FolderColor::Default {
                    Some(t.get_folder_color(color))
                } else {
                    None
                }
            })
        } else {
            None
        };
        let term_bg = match bg_tint {
            Some(tint) => tint_color(base_bg, tint, 0.025),
            None => base_bg,
        };

        let validate_paths_locally = self
            .workspace
            .read(cx)
            .is_local_daemon_project(&self.project_id);
        self.url_detector
            .update_matches(&self.terminal, validate_paths_locally);

        let Some(ref terminal) = self.terminal else {
            // An agent pane with nothing running is a stopped agent, not a
            // terminal on its way: it comes back only when asked to.
            let stopped_agent = self
                .workspace
                .read(cx)
                .project(&self.project_id)
                .and_then(|p| p.layout.as_ref())
                .and_then(|l| l.get_at_path(&self.layout_path))
                .is_some_and(|node| node.is_agent());
            let message = if stopped_agent {
                "The agent stopped. Start or resume it from the agent panel."
            } else {
                "Starting terminal\u{2026}"
            };
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgb(t.text_muted))
                .child(message)
                .into_any_element();
        };

        let terminal_clone = terminal.clone();
        let focus_handle = self.focus_handle.clone();
        let zoom_level = self
            .workspace
            .read(cx)
            .get_terminal_zoom(&self.project_id, &self.layout_path);

        let element_bounds_setter = {
            let entity = cx.entity().downgrade();
            let window_id = self.window_id;
            let project_id = self.project_id.clone();
            let layout_path = self.layout_path.clone();
            let fh = self.focus_handle.clone();
            move |bounds: Bounds<Pixels>, _window: &mut Window, cx: &mut App| {
                if let Some(window_id) = window_id {
                    register_pane_bounds(
                        window_id,
                        project_id.clone(),
                        layout_path.clone(),
                        bounds,
                        Some(fh.clone()),
                    );
                }

                if let Some(entity) = entity.upgrade() {
                    entity.update(cx, |this, _| {
                        this.element_bounds = Some(bounds);
                    });
                }
            }
        };

        let render_settings = crate::terminal_view_settings(cx);

        div()
            .id("terminal-content")
            .size_full()
            .min_h_0()
            .relative()
            .bg(rgb(t.bg_primary))
            .cursor(CursorStyle::Arrow)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    if this.scrollbar.read(cx).is_dragging() {
                        this.end_scrollbar_drag(cx);
                        return;
                    }
                    this.handle_mouse_down(event, window, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
                if this.scrollbar.read(cx).is_dragging() {
                    this.update_scrollbar_drag(f32::from(event.position.y), cx);
                    return;
                }
                this.handle_mouse_move(event, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, _window, cx| {
                    if this.scrollbar.read(cx).is_dragging() {
                        this.end_scrollbar_drag(cx);
                        return;
                    }
                    this.handle_mouse_up(event, cx);
                }),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _window, cx| {
                // Track the trackpad gesture boundary so we can tell an active,
                // finger-on-the-pad scroll from its inertial momentum tail. GPUI
                // collapses the macOS momentum phase into `TouchPhase::Moved`, so
                // this flag is our only signal (see `in_scroll_inertia`).
                match event.touch_phase {
                    TouchPhase::Started => this.in_scroll_inertia = false,
                    TouchPhase::Ended => this.in_scroll_inertia = true,
                    // Cancelled means the system took the gesture, so no momentum
                    // tail follows — unwind rather than arm the inertia flag.
                    TouchPhase::Cancelled => this.in_scroll_inertia = false,
                    TouchPhase::Moved => {}
                }

                if event.modifiers.shift {
                    return;
                }
                let delta = event.delta.pixel_delta(px(17.0));

                // Only zoom on genuinely user-driven Control+scroll. Reject the
                // inertial-momentum tail of a trackpad flick — a precise (pixel)
                // delta arriving while coasting after the fingers lifted — so a
                // fast scroll that coasts into an accidental Control press can't
                // resize the font; that momentum falls through to scroll the
                // terminal instead. A real mouse wheel reports `Lines` (never
                // momentum), so wheel-driven Control+scroll always zooms.
                let is_inertial_momentum =
                    this.in_scroll_inertia && matches!(event.delta, ScrollDelta::Pixels(_));

                if event.modifiers.control && !is_inertial_momentum {
                    let current_zoom = this
                        .workspace
                        .read(cx)
                        .get_terminal_zoom(&this.project_id, &this.layout_path);
                    let zoom_delta = if f32::from(delta.y) > 0.0 { 0.1 } else { -0.1 };
                    let new_zoom = (current_zoom + zoom_delta).clamp(0.5, 3.0);
                    let project_id = this.project_id.clone();
                    let layout_path = this.layout_path.clone();
                    this.workspace.update(cx, |workspace, cx| {
                        workspace.set_terminal_zoom(&project_id, &layout_path, new_zoom, cx);
                    });
                } else {
                    this.handle_scroll(
                        f32::from(delta.y),
                        event.position,
                        event.modifiers.shift,
                        cx,
                    );
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                    if this.try_forward_mouse_press(2, event.position, &event.modifiers, cx) {
                        cx.notify();
                        return;
                    }
                    let has_selection = this
                        .terminal
                        .as_ref()
                        .map(|t| t.has_selection())
                        .unwrap_or(false);
                    let link_url =
                        this.pixel_to_cell(event.position)
                            .and_then(|(col, row, _side)| {
                                this.url_detector
                                    .find_at(col, row)
                                    .filter(|m| m.kind == LinkKind::Url)
                                    .map(|m| m.url)
                            });
                    cx.emit(TerminalContentEvent::RequestContextMenu {
                        position: event.position,
                        has_selection,
                        link_url,
                    });
                }),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|this, event: &MouseUpEvent, _window, cx| {
                    if this.try_forward_mouse_release(2, event.position, &event.modifiers) {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                    if this.try_forward_mouse_press(1, event.position, &event.modifiers, cx) {
                        cx.notify();
                    } else {
                        #[cfg(target_os = "linux")]
                        if let Some(ref terminal) = this.terminal
                            && let Some(item) = cx.read_from_primary()
                            && let Some(text) = item.text()
                            && !text.is_empty()
                        {
                            terminal.send_paste(&text);
                        }
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|this, event: &MouseUpEvent, _window, cx| {
                    if this.try_forward_mouse_release(1, event.position, &event.modifiers) {
                        cx.notify();
                    }
                }),
            )
            .child(
                canvas(element_bounds_setter, |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .child(
                div().size_full().p(px(4.0)).bg(rgb(term_bg)).child(
                    TerminalElement::new(terminal_clone, focus_handle, self.resize_viewer_id)
                        .with_render_cache(self.render_cache.clone())
                        .with_zoom(zoom_level)
                        .with_bg_tint(bg_tint)
                        .with_search(self.search_matches.clone(), self.search_current_index)
                        .with_urls(
                            self.url_detector.matches_arc(),
                            self.url_detector.hovered_group(),
                        )
                        .with_cursor_visible(self.cursor_visible)
                        .with_cursor_style(render_settings.cursor_style),
                ),
            )
            .child(
                self.scrollbar
                    .update(cx, |scrollbar, cx| scrollbar.element(cx)),
            )
            .into_any_element()
    }
}

impl Drop for TerminalContent {
    fn drop(&mut self) {
        self.deregister_resize_viewer();
        self.deregister_focus_reporter();
    }
}

impl EventEmitter<TerminalContentEvent> for TerminalContent {}

fn terminal_file_request_path(path: &str, line: Option<u32>) -> String {
    if line.is_some() {
        super::url_detector::strip_line_col_suffix(path)
    } else {
        path
    }
    .to_string()
}

/// Lines to scroll for drag-selection auto-scroll, given the pointer's `y` and
/// the terminal content's `top`/`bottom` edges (all window-space pixels).
///
/// Returns 0 while the pointer is between the edges. Past an edge the magnitude
/// grows super-linearly with distance (a far drag scrolls fast) but is capped at
/// ±3 lines per tick so a flick can't jump pages. Positive scrolls up toward
/// history, negative scrolls down toward the prompt. Matches Zed's terminal.
fn autoscroll_lines(y: f32, top: f32, bottom: f32, cell_height: f32) -> i32 {
    if cell_height <= 0.0 {
        return 0;
    }
    let lines = if y < top {
        ((top - y).powf(1.1) / cell_height).ceil() as i32
    } else if y > bottom {
        -(((y - bottom).powf(1.1) / cell_height).ceil() as i32)
    } else {
        0
    };
    lines.clamp(-3, 3)
}

#[cfg(test)]
mod tests {
    use super::{TerminalContent, autoscroll_lines, terminal_file_request_path};
    use gpui::{AppContext as _, TestAppContext};
    use okena_workspace::request_broker::RequestBroker;
    use okena_workspace::state::{Workspace, WorkspaceData};
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;

    /// The content is drawn behind `.cached()`, so a pane notify alone does not
    /// redraw it: new highlights must notify the content itself.
    #[gpui::test]
    fn new_search_highlights_redraw_the_content(cx: &mut TestAppContext) {
        let content = cx.update(|cx| {
            let workspace = cx.new(|_| Workspace::new(WorkspaceData::empty()));
            let broker = cx.new(|_| RequestBroker::new());
            cx.new(|cx| {
                TerminalContent::new(
                    cx.focus_handle(),
                    None,
                    "project".to_string(),
                    Vec::new(),
                    workspace,
                    broker,
                    cx,
                )
            })
        });
        let notifies = Rc::new(Cell::new(0));
        cx.update(|cx| {
            let notifies = notifies.clone();
            cx.observe(&content, move |_, _| notifies.set(notifies.get() + 1))
                .detach();
        });

        content.update(cx, |content, cx| {
            content.set_search_highlights(Arc::new(Vec::new()), Some(0), cx);
        });
        cx.run_until_parked();

        assert_eq!(notifies.get(), 1);
    }

    const CELL: f32 = 16.0;
    const TOP: f32 = 100.0;
    const BOTTOM: f32 = 500.0;

    #[test]
    fn no_scroll_within_bounds() {
        assert_eq!(autoscroll_lines(TOP, TOP, BOTTOM, CELL), 0);
        assert_eq!(autoscroll_lines(300.0, TOP, BOTTOM, CELL), 0);
        assert_eq!(autoscroll_lines(BOTTOM, TOP, BOTTOM, CELL), 0);
    }

    #[test]
    fn scrolls_up_past_top_edge() {
        // Just above the top edge: one line toward history.
        assert_eq!(autoscroll_lines(TOP - 1.0, TOP, BOTTOM, CELL), 1);
        // Far above the top: clamped to the +3 ceiling.
        assert_eq!(autoscroll_lines(TOP - 1000.0, TOP, BOTTOM, CELL), 3);
    }

    #[test]
    fn scrolls_down_past_bottom_edge() {
        assert_eq!(autoscroll_lines(BOTTOM + 1.0, TOP, BOTTOM, CELL), -1);
        assert_eq!(autoscroll_lines(BOTTOM + 1000.0, TOP, BOTTOM, CELL), -3);
    }

    #[test]
    fn magnitude_is_clamped_to_three_lines() {
        for dy in [50.0_f32, 100.0, 500.0, 5000.0] {
            assert!((1..=3).contains(&autoscroll_lines(TOP - dy, TOP, BOTTOM, CELL)));
            assert!((-3..=-1).contains(&autoscroll_lines(BOTTOM + dy, TOP, BOTTOM, CELL)));
        }
    }

    #[test]
    fn zero_cell_height_is_safe() {
        assert_eq!(autoscroll_lines(TOP - 50.0, TOP, BOTTOM, 0.0), 0);
    }

    #[test]
    fn detected_source_position_is_removed_from_request_path() {
        assert_eq!(
            terminal_file_request_path("src/main.rs:42:7", Some(42)),
            "src/main.rs"
        );
    }

    #[test]
    fn file_uri_without_detected_position_keeps_numeric_filename() {
        assert_eq!(
            terminal_file_request_path("file:///tmp/release:42", None),
            "file:///tmp/release:42"
        );
    }
}
