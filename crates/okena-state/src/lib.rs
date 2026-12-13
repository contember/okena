#![cfg_attr(not(test), warn(clippy::unwrap_used, clippy::expect_used))]

//! okena-state — Pure data types for workspace state.
//!
//! Holds the serializable data structures that describe a workspace:
//! projects, folders, layouts (re-exported from `okena-layout`), worktree
//! metadata, hook terminals, and lifecycle hooks configuration. No GPUI,
//! no behavior beyond a few pure helpers.

pub mod active_agents;
pub mod agent_groups;
pub mod agent_links;
pub mod agent_order;
pub mod agent_tree;
mod hooks_config;
mod toast;
mod transient;
mod window_id;
mod window_state;
mod windows;
mod workspace_data;

pub use hooks_config::{HooksConfig, ProjectHooks, TerminalHooks, WorktreeHooks};
pub use okena_core::worktree_setup::{
    AssignedPort, PortRange, PortSpec, SecretFile, SetupSource, SetupSources, WorktreeSetup,
};
pub use okena_layout::{LayoutNode, SplitDirection};
pub use toast::{Toast, ToastAction, ToastActionStyle, ToastLevel};
pub use transient::{DropZone, FocusedTerminalState, PendingWorktreeClose};
pub use window_id::WindowId;
pub use window_state::{
    AgentListView, AgentSortMode, CanvasPoint, CanvasViewport, ProjectLayoutMode, ProjectSortMode,
    SidebarTreeState, WindowBounds, WindowState,
};
pub use workspace_data::{
    AgentRole, FolderData, HookTerminalEntry, HookTerminalStatus, ProjectData, WorkspaceData,
    WorktreeMetadata, is_bash_prompt_title, now_unix_seconds,
};
