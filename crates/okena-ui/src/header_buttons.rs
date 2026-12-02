//! Shared header action buttons for terminal panes and tab groups.
//!
//! This module provides reusable button definitions to ensure consistency
//! between regular terminal mode and tab group mode.

use crate::theme::ThemeColors;
use gpui::*;

/// All available header actions for terminal panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderAction {
    SplitVertical,
    SplitHorizontal,
    AddTab,
    More,
    TerminalActions,
    Close,
    ZoomPrev,
    ZoomNext,
    ExitZoom,
}

impl HeaderAction {
    /// Returns the icon path for this action.
    pub fn icon(&self) -> &'static str {
        match self {
            HeaderAction::SplitVertical => "icons/split-vertical.svg",
            HeaderAction::SplitHorizontal => "icons/split-horizontal.svg",
            HeaderAction::AddTab => "icons/tabs.svg",
            HeaderAction::More => "icons/more-horizontal.svg",
            HeaderAction::TerminalActions => "icons/terminal.svg",
            HeaderAction::Close => "icons/close.svg",
            HeaderAction::ZoomPrev => "icons/chevron-left.svg",
            HeaderAction::ZoomNext => "icons/chevron-right.svg",
            HeaderAction::ExitZoom => "icons/close.svg",
        }
    }

    /// Returns the default tooltip text for this action.
    pub fn tooltip(&self) -> &'static str {
        match self {
            HeaderAction::SplitVertical => "Split Vertical",
            HeaderAction::SplitHorizontal => "Split Horizontal",
            HeaderAction::AddTab => "Add Tab",
            HeaderAction::More => "More Terminal Actions",
            HeaderAction::TerminalActions => "Focused Terminal Actions",
            HeaderAction::Close => "Close",
            HeaderAction::ZoomPrev => "Previous Terminal",
            HeaderAction::ZoomNext => "Next Terminal",
            HeaderAction::ExitZoom => "Exit Zoom",
        }
    }

    /// Returns true if this is a close/exit action (for red hover styling).
    pub fn is_close(&self) -> bool {
        matches!(self, HeaderAction::Close | HeaderAction::ExitZoom)
    }

    /// Returns the element ID prefix for this action.
    pub fn id_prefix(&self) -> &'static str {
        match self {
            HeaderAction::SplitVertical => "split-vertical-btn",
            HeaderAction::SplitHorizontal => "split-horizontal-btn",
            HeaderAction::AddTab => "add-tab-btn",
            HeaderAction::More => "more-terminal-actions-btn",
            HeaderAction::TerminalActions => "focused-terminal-actions-btn",
            HeaderAction::Close => "close-btn",
            HeaderAction::ZoomPrev => "zoom-prev-btn",
            HeaderAction::ZoomNext => "zoom-next-btn",
            HeaderAction::ExitZoom => "zoom-exit-btn",
        }
    }
}

/// Button size configuration.
#[derive(Clone, Copy)]
pub struct ButtonSize {
    pub button: f32,
    pub icon: f32,
}

impl ButtonSize {
    /// Compact size for tab group headers (20px button, 12px icon).
    pub const COMPACT: Self = Self {
        button: 20.0,
        icon: 12.0,
    };
}

/// Renders a header button base element without click handler.
/// The caller should attach `.on_click()` to handle the action.
///
/// # Arguments
/// * `action` - The action this button represents
/// * `id_suffix` - Unique suffix for the element ID
/// * `size` - Button and icon size configuration
/// * `t` - Theme reference
/// * `tooltip_override` - Optional tooltip text override (e.g., "Close Tab" instead of "Close")
/// * `gpui_action` - Optional GPUI action for keybinding display in tooltips
pub fn header_button_base(
    action: HeaderAction,
    id_suffix: &str,
    size: ButtonSize,
    t: &ThemeColors,
    tooltip_override: Option<&'static str>,
    gpui_action: Option<crate::shortcuts::ActionShortcut>,
) -> Stateful<Div> {
    let tooltip_text = tooltip_override.unwrap_or_else(|| action.tooltip());
    header_button_plain(action, id_suffix, size, t).tooltip(move |window, cx| match &gpui_action {
        Some(shortcut) => shortcut.tooltip(tooltip_text, window, cx),
        None => crate::shortcuts::action_tooltip(tooltip_text, None, window, cx),
    })
}

/// A header button with no tooltip, for one that opens something of its own
/// on hover: a tooltip would land on top of it.
pub fn header_button_plain(
    action: HeaderAction,
    id_suffix: &str,
    size: ButtonSize,
    t: &ThemeColors,
) -> Stateful<Div> {
    let bg_hover = t.bg_hover;

    let base = div()
        .id(format!("{}-{}", action.id_prefix(), id_suffix))
        .debug_selector(|| format!("{}-{}", action.id_prefix(), id_suffix))
        .cursor_pointer()
        .w(px(size.button))
        .h(px(size.button))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(
            svg()
                .path(action.icon())
                .size(px(size.icon))
                .text_color(rgb(t.text_secondary)),
        );

    // Apply hover style - red for close, normal for others
    if action.is_close() {
        base.hover(|s| s.bg(rgba(0xf14c4c99)))
    } else {
        base.hover(move |s| s.bg(rgb(bg_hover)))
    }
}
