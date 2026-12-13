use std::collections::HashMap;

use super::types::ActionDescription;
use super::{
    AddTab, Cancel, CheckForUpdates, ClearFocus, CloseSearch, CloseTerminal,
    CollapseActiveProjects, Copy, CreateWorktree, DetachTerminal, EqualizeLayout,
    ExpandActiveProjects, ExportTerminalBuffer, FocusActiveProject, FocusDown, FocusIslandSearch,
    FocusLeft, FocusNextTerminal, FocusPrevTerminal, FocusRight, FocusSidebar, FocusUp,
    FullscreenNextTerminal, FullscreenPrevTerminal, InstallUpdate, JumpToNextFailedCommand,
    JumpToNextPrompt, JumpToPreviousFailedCommand, JumpToPreviousPrompt, MinimizeTerminal,
    NewProject, NewWindow, NextSpace, OpenSettingsFile, Paste, PreviousSpace, Quit, ResetZoom,
    RestartDaemon, ReviewChanges, SaveDocument, ScrollDown, ScrollUp, Search, SearchNext,
    SearchPrev, SendEscape, NextAgent, NextView, NextWaitingAgent, ToggleActiveAgents, PreviousAgent, PreviousView,
    ShowAgentsOverview, ShowHome, ShowLibrary, ShowProjectsOverview, CloseAgentSession, DeleteAgentSession, OpenAgentStudio, RestartAgentSession,
    StartAgentSessionFresh, StopAgentSession, ShowAiProxyActivity, ShowBranchSwitcher, ToggleInfoPanel, ToggleInfoPanelExpanded, ShowCommandPalette, ShowAgentLauncher,
    ShowContentSearch, ShowDiffViewer, ShowFileSearch, ShowHarness, ShowHookLog, ShowKeybindings,
    ShowLogConsole, ShowPairingDialog, ShowProfileManager, ShowProjectSwitcher, ShowQuickSwitcher,
    ShowSessionManager,
    ShowSettings, ShowThemeSelector, ShowWhatsNew, SplitHorizontal, SplitVertical,
    StartAllServices, StopAllServices, SwitchToSpace1, SwitchToSpace2, SwitchToSpace3,
    SwitchToSpace4, SwitchToSpace5, SwitchToSpace6, SwitchToSpace7, SwitchToSpace8, SwitchToSpace9,
    ToggleFullscreen, ToggleOverviewSearch, TogglePaneSwitcher, ToggleProjectLayout,
    ToggleProjectVisibility, ToggleSidebar, ToggleSidebarAutoHide, ToggleStatusLanes, ToggleUnread,
    ZoomIn, ZoomOut,
};

/// Names for the nine numbered space actions, in position order.
///
/// Spelled out because `ActionDescription` holds `&'static str`s and a boxed
/// action factory — neither can be built from a loop variable.
const SPACE_SWITCH_NAMES: [&str; 9] = [
    "Switch to space 1",
    "Switch to space 2",
    "Switch to space 3",
    "Switch to space 4",
    "Switch to space 5",
    "Switch to space 6",
    "Switch to space 7",
    "Switch to space 8",
    "Switch to space 9",
];

const SPACE_SWITCH_DESCRIPTIONS: [&str; 9] = [
    "Switch to the first space (always Default)",
    "Switch to the second space",
    "Switch to the third space",
    "Switch to the fourth space",
    "Switch to the fifth space",
    "Switch to the sixth space",
    "Switch to the seventh space",
    "Switch to the eighth space",
    "Switch to the ninth space",
];

type ActionFactory = fn() -> Box<dyn gpui::Action>;

const SPACE_SWITCH_FACTORIES: [ActionFactory; 9] = [
    || Box::new(SwitchToSpace1),
    || Box::new(SwitchToSpace2),
    || Box::new(SwitchToSpace3),
    || Box::new(SwitchToSpace4),
    || Box::new(SwitchToSpace5),
    || Box::new(SwitchToSpace6),
    || Box::new(SwitchToSpace7),
    || Box::new(SwitchToSpace8),
    || Box::new(SwitchToSpace9),
];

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
            name: "Expand / Collapse Project or Agent",
            description: "Expand the active project or agent to fill the view, or collapse it back to the overview",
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
        "NextSpace",
        ActionDescription {
            name: "Next space",
            description: "Switch to the next space, wrapping at the end",
            category: "Spaces",
            factory: || Box::new(NextSpace),
        },
    );
    map.insert(
        "PreviousSpace",
        ActionDescription {
            name: "Previous space",
            description: "Switch to the previous space, wrapping at the start",
            category: "Spaces",
            factory: || Box::new(PreviousSpace),
        },
    );
    for (action, n) in crate::keybindings::SPACE_SWITCH_ACTIONS {
        map.insert(
            action,
            ActionDescription {
                name: SPACE_SWITCH_NAMES[n - 1],
                description: SPACE_SWITCH_DESCRIPTIONS[n - 1],
                category: "Spaces",
                factory: SPACE_SWITCH_FACTORIES[n - 1],
            },
        );
    }
    map.insert(
        "ShowHarness",
        ActionDescription {
            name: "Show Tasks",
            description: "Open Tasks",
            category: "Views",
            factory: || Box::new(ShowHarness),
        },
    );
    map.insert(
        "SaveDocument",
        ActionDescription {
            name: "Save Document",
            description: "Save the Library document being edited",
            category: "Harness",
            factory: || Box::new(SaveDocument),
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
        "ShowAgentLauncher",
        ActionDescription {
            name: "Start Agent",
            description: "Start an agent in a project or on a machine",
            category: "Global",
            factory: || Box::new(ShowAgentLauncher),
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
        "ShowQuickSwitcher",
        ActionDescription {
            name: "Switch to Agent or Project",
            description: "Search the agents and projects in this space and go to one",
            category: "Global",
            factory: || Box::new(ShowQuickSwitcher),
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
        "ToggleOverviewSearch",
        ActionDescription {
            name: "Toggle Search Island",
            description: "Open or close the search island on Tasks and Library",
            category: "Layout",
            factory: || Box::new(ToggleOverviewSearch),
        },
    );
    map.insert(
        "FocusIslandSearch",
        ActionDescription {
            name: "Search This Page",
            description: "Put the cursor in the search island on Tasks and Library, opening it first if it is closed. A focused terminal keeps the key for its own search",
            category: "Layout",
            factory: || Box::new(FocusIslandSearch),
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
        "ToggleInfoPanel",
        ActionDescription {
            name: "Toggle Info Panel",
            description: "Show or hide the focused project's or session's info panel",
            category: "Layout",
            factory: || Box::new(ToggleInfoPanel),
        },
    );
    map.insert(
        "ToggleInfoPanelExpanded",
        ActionDescription {
            name: "Expand Info Panel",
            description: "Expand the focused info panel (a session's summary card to its full panel), or shrink it back",
            category: "Layout",
            factory: || Box::new(ToggleInfoPanelExpanded),
        },
    );

    map.insert(
        "ShowHome",
        ActionDescription {
            name: "Show Home",
            description: "Open Home: everything going on, across every machine",
            category: "Views",
            factory: || Box::new(ShowHome),
        },
    );
    map.insert(
        "ShowAgentsOverview",
        ActionDescription {
            name: "Show Agents",
            description: "Open the Agents overview: every agent session side by side",
            category: "Views",
            factory: || Box::new(ShowAgentsOverview),
        },
    );
    map.insert(
        "ShowProjectsOverview",
        ActionDescription {
            name: "Show Projects",
            description: "Open the Projects overview",
            category: "Views",
            factory: || Box::new(ShowProjectsOverview),
        },
    );
    map.insert(
        "ShowLibrary",
        ActionDescription {
            name: "Show Library",
            description: "Open the Library",
            category: "Views",
            factory: || Box::new(ShowLibrary),
        },
    );
    map.insert(
        "NextView",
        ActionDescription {
            name: "Next View",
            description: "Step to the next view in the sidebar's list: Home, Agents, Projects, Tasks, Library",
            category: "Views",
            factory: || Box::new(NextView),
        },
    );
    map.insert(
        "PreviousView",
        ActionDescription {
            name: "Previous View",
            description: "Step to the previous view in the sidebar's list",
            category: "Views",
            factory: || Box::new(PreviousView),
        },
    );
    map.insert(
        "NextAgent",
        ActionDescription {
            name: "Next Agent",
            description: "Go to the next agent session, in the Agents list's order",
            category: "Agents",
            factory: || Box::new(NextAgent),
        },
    );
    map.insert(
        "PreviousAgent",
        ActionDescription {
            name: "Previous Agent",
            description: "Go to the previous agent session, in the Agents list's order",
            category: "Agents",
            factory: || Box::new(PreviousAgent),
        },
    );
    map.insert(
        "NextWaitingAgent",
        ActionDescription {
            name: "Next Waiting Agent",
            description: "Go to the next agent session that is waiting on you",
            category: "Agents",
            factory: || Box::new(NextWaitingAgent),
        },
    );
    map.insert(
        "ToggleActiveAgents",
        ActionDescription {
            name: "Toggle Active Agents View",
            description: "Switch the sidebar's Agents list between one flat list of the agents that need you first and the list grouped by project",
            category: "Agents",
            factory: || Box::new(ToggleActiveAgents),
        },
    );
    map.insert(
        "RestartAgentSession",
        ActionDescription {
            name: "Restart Agent Session",
            description: "Get the focused session's agent going again: reopen a closed session, resume a stopped agent, restart a running one",
            category: "Agents",
            factory: || Box::new(RestartAgentSession),
        },
    );
    map.insert(
        "StartAgentSessionFresh",
        ActionDescription {
            name: "Start Agent From Brief",
            description: "Start the focused session's agent on a new conversation from its brief (a stopped or closed session)",
            category: "Agents",
            factory: || Box::new(StartAgentSessionFresh),
        },
    );
    map.insert(
        "StopAgentSession",
        ActionDescription {
            name: "Stop Agent",
            description: "Stop the focused session's agent; its pane and worktrees stay",
            category: "Agents",
            factory: || Box::new(StopAgentSession),
        },
    );
    map.insert(
        "CloseAgentSession",
        ActionDescription {
            name: "Close Agent Session",
            description: "Close the focused session, keeping its worktrees and branches",
            category: "Agents",
            factory: || Box::new(CloseAgentSession),
        },
    );
    map.insert(
        "DeleteAgentSession",
        ActionDescription {
            name: "Delete Agent Session",
            description: "Ask to delete the focused session; Enter confirms, Escape cancels",
            category: "Agents",
            factory: || Box::new(DeleteAgentSession),
        },
    );
    map.insert(
        "OpenAgentStudio",
        ActionDescription {
            name: "Open Agent Studio",
            description: "Open the studio for the focused session: the agent and everything around it",
            category: "Agents",
            factory: || Box::new(OpenAgentStudio),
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
