use std::collections::HashMap;

use super::types::ActionDescription;
use super::{
    AddTab, Cancel, CheckAgentSessionLinks, CheckForUpdates, ClearFocus, CloseSearch,
    CloseTerminal, CollapseActiveProjects, Copy, CreateWorktree, DetachTerminal, EqualizeLayout,
    ExpandActiveProjects, ExportTerminalBuffer, FocusActiveProject, FocusDown, FocusLeft,
    FocusNextTerminal, FocusPrevTerminal, FocusRight, FocusSidebar, FocusUp,
    FullscreenNextTerminal, FullscreenPrevTerminal, InstallUpdate, JumpToNextFailedCommand,
    JumpToNextPrompt, JumpToPreviousFailedCommand, JumpToPreviousPrompt, MinimizeTerminal,
    NewProject, NewWindow, OpenSettingsFile, Paste, Quit, ResetZoom, RestartDaemon, ReviewChanges,
    ScrollDown, ScrollUp, Search, SearchNext, SearchPrev, SendEscape, ShowAiProxyActivity,
    ShowBranchSwitcher, ShowCommandPalette, ShowContentSearch, ShowDiffViewer, ShowFileSearch,
    ShowHookLog, ShowKeybindings, ShowLogConsole, ShowPairingDialog, ShowProfileManager,
    ShowProjectSwitcher, ShowSessionManager, ShowSettings, ShowThemeSelector, ShowWhatsNew,
    SplitHorizontal, SplitVertical, StartAllServices, StopAllServices, ToggleFullscreen,
    TogglePaneSwitcher, ToggleProjectLayout, ToggleProjectVisibility, ToggleSidebar,
    ToggleSidebarAutoHide, ToggleStatusLanes, ToggleUnread, ZoomIn, ZoomOut,
};

/// Get human-readable descriptions for all actions
pub fn get_action_descriptions() -> HashMap<&'static str, ActionDescription> {
    let mut map = HashMap::new();

    map.insert(
        "ExpandActiveProjects",
        ActionDescription {
            name: "Expand Active Projects (Terminals)",
            description: "Expand sidebar details for pinned, running and attention projects",
            category: "Global",
            factory: || Box::new(ExpandActiveProjects),
        },
    );
    map.insert(
        "CollapseActiveProjects",
        ActionDescription {
            name: "Collapse Active Projects (Terminals)",
            description: "Collapse sidebar details for pinned, running and attention projects",
            category: "Global",
            factory: || Box::new(CollapseActiveProjects),
        },
    );
    map.insert(
        "ShowPairingDialog",
        ActionDescription {
            name: "Pair a Device",
            description: "Open the device pairing dialog",
            category: "Global",
            factory: || Box::new(ShowPairingDialog),
        },
    );
    map.insert(
        "ToggleDiffLineWrap",
        ActionDescription {
            name: "Toggle Line Wrap",
            description: "Wrap long lines in Git Diff",
            category: "Git",
            factory: || Box::new(super::ToggleDiffLineWrap),
        },
    );
    map.insert(
        "ToggleDiffIgnoreWhitespace",
        ActionDescription {
            name: "Toggle Ignore Whitespace",
            description: "Ignore whitespace changes in Git Diff",
            category: "Git",
            factory: || Box::new(super::ToggleDiffIgnoreWhitespace),
        },
    );
    map.insert(
        "ToggleDiffViewMode",
        ActionDescription {
            name: "Toggle Diff Layout",
            description: "Switch between Unified and Split in Git Diff",
            category: "Git",
            factory: || Box::new(super::ToggleDiffViewMode),
        },
    );
    // Global actions
    map.insert(
        "Quit",
        ActionDescription {
            name: "Quit",
            description: "Quit Okena",
            category: "Global",
            factory: || Box::new(Quit),
        },
    );
    map.insert(
        "Cancel",
        ActionDescription {
            name: "Cancel",
            description: "Close overlay, cancel rename, or dismiss",
            category: "Global",
            factory: || Box::new(Cancel),
        },
    );
    map.insert(
        "SendEscape",
        ActionDescription {
            name: "Send Escape",
            description: "Send escape key to terminal",
            category: "Terminal",
            factory: || Box::new(SendEscape),
        },
    );
    map.insert(
        "ToggleSidebar",
        ActionDescription {
            name: "Toggle Sidebar",
            description: "Show or hide the sidebar",
            category: "Global",
            factory: || Box::new(ToggleSidebar),
        },
    );
    map.insert(
        "ToggleSidebarAutoHide",
        ActionDescription {
            name: "Toggle Auto-Hide",
            description: "Enable or disable sidebar auto-hide mode",
            category: "Global",
            factory: || Box::new(ToggleSidebarAutoHide),
        },
    );
    map.insert(
        "ClearFocus",
        ActionDescription {
            name: "Clear Focus",
            description: "Clear focus and show all projects",
            category: "Global",
            factory: || Box::new(ClearFocus),
        },
    );
    map.insert(
        "FocusActiveProject",
        ActionDescription {
            name: "Focus Active Project",
            description: "Focus the project containing the active terminal",
            category: "Global",
            factory: || Box::new(FocusActiveProject),
        },
    );

    // Fullscreen actions
    map.insert(
        "ToggleFullscreen",
        ActionDescription {
            name: "Toggle Fullscreen",
            description: "Toggle fullscreen mode for focused terminal",
            category: "Fullscreen",
            factory: || Box::new(ToggleFullscreen),
        },
    );
    map.insert(
        "FullscreenNextTerminal",
        ActionDescription {
            name: "Next Terminal",
            description: "Switch to next terminal in fullscreen",
            category: "Fullscreen",
            factory: || Box::new(FullscreenNextTerminal),
        },
    );
    map.insert(
        "FullscreenPrevTerminal",
        ActionDescription {
            name: "Previous Terminal",
            description: "Switch to previous terminal in fullscreen",
            category: "Fullscreen",
            factory: || Box::new(FullscreenPrevTerminal),
        },
    );

    // Terminal pane actions
    map.insert(
        "SplitVertical",
        ActionDescription {
            name: "Split Vertical",
            description: "Split the terminal vertically",
            category: "Terminal",
            factory: || Box::new(SplitVertical),
        },
    );
    map.insert(
        "SplitHorizontal",
        ActionDescription {
            name: "Split Horizontal",
            description: "Split the terminal horizontally",
            category: "Terminal",
            factory: || Box::new(SplitHorizontal),
        },
    );
    map.insert(
        "AddTab",
        ActionDescription {
            name: "Add Tab",
            description: "Add a new tab (creates tab group if needed)",
            category: "Terminal",
            factory: || Box::new(AddTab),
        },
    );
    map.insert(
        "CloseTerminal",
        ActionDescription {
            name: "Close Terminal",
            description: "Close the current terminal",
            category: "Terminal",
            factory: || Box::new(CloseTerminal),
        },
    );
    map.insert(
        "MinimizeTerminal",
        ActionDescription {
            name: "Minimize Terminal",
            description: "Minimize/detach the terminal",
            category: "Terminal",
            factory: || Box::new(MinimizeTerminal),
        },
    );
    map.insert(
        "ExportTerminalBuffer",
        ActionDescription {
            name: "Export Terminal Buffer",
            description: "Export the focused terminal's scrollback to a file",
            category: "Terminal",
            factory: || Box::new(ExportTerminalBuffer),
        },
    );
    map.insert(
        "DetachTerminal",
        ActionDescription {
            name: "Detach Terminal to Window",
            description: "Move the focused terminal into a separate window",
            category: "Terminal",
            factory: || Box::new(DetachTerminal),
        },
    );
    map.insert(
        "ToggleUnread",
        ActionDescription {
            name: "Mark as Unread",
            description: "Raise (or clear) the terminal's unread bell mark",
            category: "Terminal",
            factory: || Box::new(ToggleUnread),
        },
    );
    map.insert(
        "Copy",
        ActionDescription {
            name: "Copy",
            description: "Copy selected text",
            category: "Terminal",
            factory: || Box::new(Copy),
        },
    );
    map.insert(
        "AnnotateSelection",
        ActionDescription {
            name: "AnnotateSelection",
            description: "Annotate the selection and send it to this terminal",
            category: "Terminal",
            factory: || Box::new(okena_views_terminal::actions::AnnotateSelection),
        },
    );
    map.insert(
        "Paste",
        ActionDescription {
            name: "Paste",
            description: "Paste from clipboard",
            category: "Terminal",
            factory: || Box::new(Paste),
        },
    );
    map.insert(
        "ScrollUp",
        ActionDescription {
            name: "Scroll Up",
            description: "Scroll terminal output up",
            category: "Terminal",
            factory: || Box::new(ScrollUp),
        },
    );
    map.insert(
        "ScrollDown",
        ActionDescription {
            name: "Scroll Down",
            description: "Scroll terminal output down",
            category: "Terminal",
            factory: || Box::new(ScrollDown),
        },
    );
    map.insert(
        "Search",
        ActionDescription {
            name: "Search",
            description: "Open search in terminal",
            category: "Terminal",
            factory: || Box::new(Search),
        },
    );
    map.insert(
        "SearchNext",
        ActionDescription {
            name: "Search Next",
            description: "Find next search match",
            category: "Search",
            factory: || Box::new(SearchNext),
        },
    );
    map.insert(
        "SearchPrev",
        ActionDescription {
            name: "Search Previous",
            description: "Find previous search match",
            category: "Search",
            factory: || Box::new(SearchPrev),
        },
    );
    map.insert(
        "CloseSearch",
        ActionDescription {
            name: "Close Search",
            description: "Close search panel",
            category: "Search",
            factory: || Box::new(CloseSearch),
        },
    );
    map.insert(
        "JumpToPreviousPrompt",
        ActionDescription {
            name: "Jump to Previous Prompt",
            description: "Scroll to the previous shell prompt (OSC 133)",
            category: "Terminal",
            factory: || Box::new(JumpToPreviousPrompt),
        },
    );
    map.insert(
        "JumpToNextPrompt",
        ActionDescription {
            name: "Jump to Next Prompt",
            description: "Scroll forward to the next shell prompt (OSC 133)",
            category: "Terminal",
            factory: || Box::new(JumpToNextPrompt),
        },
    );
    map.insert(
        "JumpToPreviousFailedCommand",
        ActionDescription {
            name: "Jump to Previous Failed Command",
            description: "Scroll to the previous command that exited with a non-zero status (OSC 133)",
            category: "Terminal",
            factory: || Box::new(JumpToPreviousFailedCommand),
        },
    );
    map.insert(
        "JumpToNextFailedCommand",
        ActionDescription {
            name: "Jump to Next Failed Command",
            description: "Scroll forward to the next command that exited with a non-zero status (OSC 133)",
            category: "Terminal",
            factory: || Box::new(JumpToNextFailedCommand),
        },
    );

    // Zoom actions
    map.insert(
        "ZoomIn",
        ActionDescription {
            name: "Zoom In",
            description: "Increase terminal font size",
            category: "Terminal",
            factory: || Box::new(ZoomIn),
        },
    );
    map.insert(
        "ZoomOut",
        ActionDescription {
            name: "Zoom Out",
            description: "Decrease terminal font size",
            category: "Terminal",
            factory: || Box::new(ZoomOut),
        },
    );
    map.insert(
        "ResetZoom",
        ActionDescription {
            name: "Reset Zoom",
            description: "Reset terminal font size to default",
            category: "Terminal",
            factory: || Box::new(ResetZoom),
        },
    );

    // Navigation actions
    map.insert(
        "FocusLeft",
        ActionDescription {
            name: "Focus Left",
            description: "Move focus to the left terminal",
            category: "Navigation",
            factory: || Box::new(FocusLeft),
        },
    );
    map.insert(
        "FocusRight",
        ActionDescription {
            name: "Focus Right",
            description: "Move focus to the right terminal",
            category: "Navigation",
            factory: || Box::new(FocusRight),
        },
    );
    map.insert(
        "FocusUp",
        ActionDescription {
            name: "Focus Up",
            description: "Move focus to the terminal above",
            category: "Navigation",
            factory: || Box::new(FocusUp),
        },
    );
    map.insert(
        "FocusDown",
        ActionDescription {
            name: "Focus Down",
            description: "Move focus to the terminal below",
            category: "Navigation",
            factory: || Box::new(FocusDown),
        },
    );
    map.insert(
        "FocusNextTerminal",
        ActionDescription {
            name: "Focus Next",
            description: "Move focus to the next terminal",
            category: "Navigation",
            factory: || Box::new(FocusNextTerminal),
        },
    );
    map.insert(
        "FocusPrevTerminal",
        ActionDescription {
            name: "Focus Previous",
            description: "Move focus to the previous terminal",
            category: "Navigation",
            factory: || Box::new(FocusPrevTerminal),
        },
    );

    // Project actions
    // Named for the dialog it opens ("Add Project"), not for the action
    // identifier — the id stays `NewProject` so existing keybindings.json
    // overrides keep resolving.
    map.insert(
        "NewProject",
        ActionDescription {
            name: "Add Project",
            description: "Add a project to the workspace",
            category: "Project",
            factory: || Box::new(NewProject),
        },
    );
    map.insert(
        "CreateWorktree",
        ActionDescription {
            name: "Create Worktree",
            description: "Create a git worktree from the focused project",
            category: "Project",
            factory: || Box::new(CreateWorktree),
        },
    );
    map.insert(
        "ShowKeybindings",
        ActionDescription {
            name: "Show Keybindings",
            description: "Display keybinding help",
            category: "Global",
            factory: || Box::new(ShowKeybindings),
        },
    );
    map.insert(
        "ShowWhatsNew",
        ActionDescription {
            name: "What's New",
            description: "Show release notes for recent Okena versions",
            category: "Global",
            factory: || Box::new(ShowWhatsNew),
        },
    );
    map.insert(
        "ShowSessionManager",
        ActionDescription {
            name: "Session Manager",
            description: "Open session manager to save/load workspaces",
            category: "Global",
            factory: || Box::new(ShowSessionManager),
        },
    );
    map.insert(
        "ShowProfileManager",
        ActionDescription {
            name: "Profile Manager",
            description: "Open profile manager to switch, create, or delete profiles",
            category: "Global",
            factory: || Box::new(ShowProfileManager),
        },
    );
    map.insert(
        "ShowThemeSelector",
        ActionDescription {
            name: "Theme Selector",
            description: "Open theme selector to change appearance",
            category: "Global",
            factory: || Box::new(ShowThemeSelector),
        },
    );
    map.insert(
        "ShowCommandPalette",
        ActionDescription {
            name: "Command Palette",
            description: "Open command palette for quick access to all commands",
            category: "Global",
            factory: || Box::new(ShowCommandPalette),
        },
    );
    map.insert(
        "ShowSettings",
        ActionDescription {
            name: "Settings",
            description: "Open settings panel",
            category: "Global",
            factory: || Box::new(ShowSettings),
        },
    );
    map.insert(
        "OpenSettingsFile",
        ActionDescription {
            name: "Open Settings File",
            description: "Open settings JSON file in default editor",
            category: "Global",
            factory: || Box::new(OpenSettingsFile),
        },
    );
    map.insert(
        "ShowFileSearch",
        ActionDescription {
            name: "Go to File",
            description: "Quick file search in the active project",
            category: "Global",
            factory: || Box::new(ShowFileSearch),
        },
    );
    map.insert(
        "ShowContentSearch",
        ActionDescription {
            name: "Find in Files",
            description: "Search file contents in the active project",
            category: "Global",
            factory: || Box::new(ShowContentSearch),
        },
    );
    map.insert(
        "ShowProjectSwitcher",
        ActionDescription {
            name: "Switch Project",
            description: "Quick project navigation (Enter=focus, Space=toggle visibility)",
            category: "Global",
            factory: || Box::new(ShowProjectSwitcher),
        },
    );
    map.insert(
        "ShowDiffViewer",
        ActionDescription {
            name: "Show Git Diff",
            description: "View git diff for the current project",
            category: "Git",
            factory: || Box::new(ShowDiffViewer),
        },
    );
    map.insert(
        "ReviewChanges",
        ActionDescription {
            name: "Review Changes vs Base",
            description: "Diff the current branch against its base (e.g. origin/main)",
            category: "Git",
            factory: || Box::new(ReviewChanges),
        },
    );
    // Sidebar navigation
    map.insert(
        "FocusSidebar",
        ActionDescription {
            name: "Focus Sidebar",
            description: "Move keyboard focus to the sidebar for navigation",
            category: "Navigation",
            factory: || Box::new(FocusSidebar),
        },
    );

    map.insert(
        "TogglePaneSwitcher",
        ActionDescription {
            name: "Display Panes",
            description: "Show numbered overlays on panes, press a digit to focus",
            category: "Navigation",
            factory: || Box::new(TogglePaneSwitcher),
        },
    );

    // Service actions
    map.insert(
        "StartAllServices",
        ActionDescription {
            name: "Start All Services",
            description: "Start all services for the focused project",
            category: "Services",
            factory: || Box::new(StartAllServices),
        },
    );
    map.insert(
        "StopAllServices",
        ActionDescription {
            name: "Stop All Services",
            description: "Stop all services for the focused project",
            category: "Services",
            factory: || Box::new(StopAllServices),
        },
    );

    map.insert(
        "ToggleStatusLanes",
        ActionDescription {
            name: "Toggle Status Lanes",
            description: "Group this window's project columns by status: the focused project's family, or the whole overview when no project is focused (needs the status board enabled in settings)",
            category: "Global",
            factory: || Box::new(ToggleStatusLanes),
        },
    );

    map.insert(
        "ShowHookLog",
        ActionDescription {
            name: "Hook Log",
            description: "View hook execution history",
            category: "Global",
            factory: || Box::new(ShowHookLog),
        },
    );

    map.insert(
        "ShowLogConsole",
        ActionDescription {
            name: "Log Console",
            description: "Live log viewer with runtime filter",
            category: "Global",
            factory: || Box::new(ShowLogConsole),
        },
    );

    map.insert(
        "ShowAiProxyActivity",
        ActionDescription {
            name: "AI Proxy Activity",
            description: "Requests per account, failovers and errors of the AI proxy",
            category: "Global",
            factory: || Box::new(ShowAiProxyActivity),
        },
    );

    map.insert(
        "CheckAgentSessionLinks",
        ActionDescription {
            name: "Check Agent Session Links",
            description: "Recheck Auto-Resume hooks and show saved and missing sessions across all windows",
            category: "Global",
            factory: || Box::new(CheckAgentSessionLinks),
        },
    );
    map.insert(
        "CheckForUpdates",
        ActionDescription {
            name: "Check for Updates",
            description: "Check for a new version of Okena",
            category: "Global",
            factory: || Box::new(CheckForUpdates),
        },
    );
    map.insert(
        "InstallUpdate",
        ActionDescription {
            name: "Install Update",
            description: "Install a downloaded update",
            category: "Global",
            factory: || Box::new(InstallUpdate),
        },
    );
    map.insert(
        "EqualizeLayout",
        ActionDescription {
            name: "Equalize Layout",
            description: "Equalize columns and panes to match the focused one",
            category: "Layout",
            factory: || Box::new(EqualizeLayout),
        },
    );
    map.insert(
        "ToggleProjectLayout",
        ActionDescription {
            name: "Toggle Project Layout",
            description: "Cycle the window's project layout: columns, rows, grid",
            category: "Layout",
            factory: || Box::new(ToggleProjectLayout),
        },
    );
    map.insert(
        "ToggleProjectVisibility",
        ActionDescription {
            name: "Hide Project",
            description: "Hide the active project from this window's overview (Cmd+E, Space to bring one back)",
            category: "Layout",
            factory: || Box::new(ToggleProjectVisibility),
        },
    );
    map.insert(
        "ShowBranchSwitcher",
        ActionDescription {
            name: "Switch Git Branch",
            description: "Open the branch switcher for the focused project",
            category: "Git",
            factory: || Box::new(ShowBranchSwitcher),
        },
    );

    map.insert(
        "NewWindow",
        ActionDescription {
            name: "New Window",
            description: "Open an additional window onto the workspace",
            category: "Window",
            factory: || Box::new(NewWindow),
        },
    );

    map.insert(
        "RestartDaemon",
        ActionDescription {
            name: "Restart Daemon",
            description: "Restart the local daemon (ends all terminal sessions) and reconnect",
            category: "Global",
            factory: || Box::new(RestartDaemon),
        },
    );

    map
}
