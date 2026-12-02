#![cfg_attr(not(test), warn(clippy::unwrap_used, clippy::expect_used))]

//! Okena UI component library.
//!
//! Reusable UI components, design tokens, and theme helpers for the Okena terminal.

pub mod activity_repaint;
pub mod agent_launcher;
pub mod ago;
pub mod badge;
pub mod board;
pub mod button;
pub mod chip;
pub mod chip_search;
pub mod click_detector;
pub mod code_block;
pub mod color_dot;
pub mod color_utils;
pub mod context_menu_backdrop;
pub mod dialog_actions;
pub mod dropdown;
pub mod empty_state;
pub mod expand;
pub mod file_icon;
mod focusable;
pub mod header_action_bar;
pub mod header_buttons;
pub mod icon_action_button;
pub mod icon_button;
pub mod identity_color;
pub mod input;
pub mod list_row;
pub mod menu;
pub mod metrics;
pub mod modal;
pub mod overlay;
pub mod popover;
pub mod rename_state;
pub mod resizable_sidebar;
pub mod resize_handle;
pub mod scrollbar;
pub mod selectable_list;
pub mod settings;
pub mod shortcuts;
pub mod simple_input;
pub mod submenu;
pub mod text_utils;
pub mod theme;
pub mod title_subtitle;
pub mod toggle;
pub mod tokens;
pub mod truncated_text;
