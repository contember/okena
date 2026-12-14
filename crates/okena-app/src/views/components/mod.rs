//! Reusable UI components.
//!
//! This module contains reusable components:
//! - Simple input field
//! - The search island's drawing, shared by every page that has one
//! - The add-a-root form Settings and the Roots page share
//! - Path auto-complete input
//! - Modal backdrop and content builders
//! - Dropdown select component
//! - Rename state management
//! - Syntax highlighting utilities
//! - Virtualized code view

pub mod add_root_form;
pub mod dropdown;
pub mod file_icon;
pub(crate) mod island;
pub mod launch_pickers;
pub mod project_groups;
pub mod list_overlay;
pub mod modal_backdrop;
pub mod path_autocomplete;
pub mod project_nav;
pub mod simple_input;
pub mod source_editor;
pub mod ui_helpers;

pub use dropdown::{dropdown_anchored_below, dropdown_button, dropdown_option, dropdown_overlay};
pub use list_overlay::{
    ListOverlayAction, ListOverlayConfig, ListOverlayState, handle_list_overlay_key,
    substring_filter,
};
pub use modal_backdrop::{modal_backdrop, modal_content, modal_header};
pub use path_autocomplete::PathAutoCompleteState;
pub use simple_input::{SimpleInput, SimpleInputState};
pub mod worktree_card;
pub use ui_helpers::{
    badge, button, input_container, keyboard_hints_footer, labeled_input, menu_item,
};
pub use worktree_card::{WorktreeSummary, render_worktree_card};
pub mod asset_row;
pub use asset_row::{
    AgentAsk, AgentAsks, AssetRowOptions, ReviewAsks, ReviewHost, ReviewPicker, is_open_pr,
    render_asset_row, render_asset_row_opts, render_asset_row_with,
};
pub mod agent_state;
