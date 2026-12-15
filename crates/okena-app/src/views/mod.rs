//! Application views.
//!
//! This module contains all UI views organized into submodules:
//! - `layout` - Layout management (containers, splits, terminal panes)
//! - `panels` - Side panels (sidebar, project columns, status bar)
//! - `overlays` - Modal overlays (fullscreen, command palette, settings, etc.)
//! - `chrome` - Window chrome (title bar, header buttons)
//! - `components` - Reusable UI components (inputs, etc.)
//!
//! The per-window view is in this module as `window.rs`.

// Submodules
pub(crate) mod agent_jump;
pub mod agent_session;
pub mod agent_studio;
pub mod canvas_kit;
pub mod chrome;
pub mod components;
pub mod extension_agents;
pub mod extensions_page;
pub mod harness;
pub(crate) mod host_route;
pub mod known_tasks;
pub mod launch_briefs;
pub mod layout;
pub mod overlay_manager;
pub mod overlays;
pub mod panels;
pub mod project_canvas;
pub mod project_hover;
pub mod project_info;
pub mod projects_overview;
pub mod sidebar_controller;
pub mod tips;
pub mod window;
pub(crate) mod wireframes;
