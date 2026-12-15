use okena_core::theme::ThemeMode;
// A space's Library origins. They live in `okena-core` so the wire
// and the CLI can name them too; re-exported here because `settings::` is
// where every caller already looks for them.
pub use okena_core::spaces::{
    DEFAULT_FREEFORM_CLONE_DIR, DEFAULT_KNOWLEDGE_CLONE_DIR, DEFAULT_SPEC_CLONE_DIR,
    FreeformConfig, KnowledgeConfig, LibraryConfig, SpaceData, SpecDiscoveryConfig,
};
pub use okena_core::types::{
    BoardColumn, DiffViewMode, StatusBarStyle, WorktreeMarker, default_board_columns,
};
use okena_terminal::pane_scope::PaneMemoryLimits;
use okena_terminal::session_backend::SessionBackend;
use okena_terminal::shell_config::ShellType;
use okena_terminal::terminal::{MAX_SCROLLBACK_LINES, MIN_SCROLLBACK_LINES};
use okena_transport::client::RemoteConnectionConfig;

use anyhow::Result;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

/// Density of the project column header.
///
/// `Compact` (default) packs project name and git status on a single 34px row.
/// `Comfortable` splits into two rows — name/actions on top, git info (branch
/// dropdown, PR badge, diff stats, ahead/behind, worktree indicator) below.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HeaderDensity {
    #[default]
    Compact,
    Comfortable,
}

impl HeaderDensity {
    pub fn display_name(self) -> &'static str {
        match self {
            HeaderDensity::Compact => "Compact",
            HeaderDensity::Comfortable => "Comfortable",
        }
    }

    pub fn all_variants() -> &'static [HeaderDensity] {
        &[HeaderDensity::Compact, HeaderDensity::Comfortable]
    }
}

/// Terminal cursor shape.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CursorShape {
    /// Full-cell block cursor (default, Linux-style)
    #[default]
    Block,
    /// Thin vertical bar cursor (editor-style)
    Bar,
    /// Horizontal underline cursor
    Underline,
}

impl CursorShape {
    pub fn display_name(self) -> &'static str {
        match self {
            CursorShape::Block => "Block",
            CursorShape::Bar => "Bar",
            CursorShape::Underline => "Underline",
        }
    }

    pub fn all_variants() -> &'static [CursorShape] {
        &[CursorShape::Block, CursorShape::Bar, CursorShape::Underline]
    }
}

// Hook configuration types live in `okena-state` to keep them GPUI-free.
pub use okena_state::{HooksConfig, ProjectHooks, TerminalHooks, WorktreeHooks};

/// Engineering-harness configuration.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HarnessConfig {
    /// Directory an agent session runs in when a task spans several projects.
    ///
    /// A multi-project task needs one working directory above the individual
    /// repos so the agent can see every worktree it was given. When unset, the
    /// daemon falls back to the parent directory of the first assigned project,
    /// which is right for the common `~/p/<repo>` layout and wrong for repos
    /// scattered across the disk — hence the override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_root: Option<String>,

    /// Program to launch when starting work on a task, e.g. `claude`.
    ///
    /// Unset means okena creates the worktrees and leaves you a normal shell —
    /// launching an AI agent is opt-in, not something that happens to you
    /// because you clicked "Start work".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_command: Option<String>,

    /// Permission options and extra arguments for each agent okena knows.
    ///
    /// Added to every launch of that agent and to its restarts, alongside the
    /// brief — never instead of it. A command okena does not know gets none.
    /// Replaces the old global `agent_args`, which a settings file may still
    /// carry: it is ignored and dropped on the next save.
    #[serde(default, skip_serializing_if = "AgentOptions::is_unset")]
    pub agents: AgentOptions,

    /// Point launched agents at okena's own MCP server automatically, and hand
    /// them the hooks that report their turns (Claude Code's `--settings`
    /// hooks, Codex's `notify`).
    ///
    /// On by default: the whole value of the harness is that an agent can ask
    /// okena what task it is on and report back, and requiring every user to
    /// hand-edit an MCP config first would mean almost nobody does. Off, an
    /// agent's state is read from its terminal alone.
    #[serde(default = "default_true")]
    pub agent_mcp_injection: bool,

    // The fields below named the *one* task backend, the *one* set of Specs
    // roots and the *one* set of Knowledge roots a profile had before spaces.
    // Each space owns its own now ([`AppSettings::spaces`], under `library`
    // since QBL-440), so these
    // are read once to build the Default space and never written again —
    // `skip_serializing` is what makes them disappear on the next save instead
    // of lingering as a second, silently ignored source of truth.
    /// Legacy: the one task manager the harness read, by provider id.
    /// Becomes the Default space's connection.
    #[serde(default, rename = "task_provider", skip_serializing)]
    pub legacy_task_provider: Option<String>,

    /// Legacy single spec repository, superseded by `specs` before spaces
    /// existed. Folded into the Default space's `library.spec.folders`.
    #[serde(default, rename = "spec_repo", skip_serializing)]
    pub legacy_spec_repo: Option<String>,

    /// Legacy: where the Specs view found OpenSpec roots. Becomes the Default
    /// space's `library.spec`.
    #[serde(default, rename = "specs", skip_serializing)]
    pub legacy_specs: Option<SpecDiscoveryConfig>,

    /// Legacy: knowledge discovery. Becomes the Default space's
    /// `library.knowledge`.
    #[serde(default, rename = "knowledge", skip_serializing)]
    pub legacy_knowledge: Option<KnowledgeConfig>,

    /// Override the flags used to hand an agent its MCP config.
    ///
    /// `{config}` is replaced with the generated file's path. Set this when an
    /// agent's CLI differs from the built-in default, so a changed flag is a
    /// settings edit rather than a wait for a release.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_mcp_args: Option<Vec<String>>,
}

impl Default for HarnessConfig {
    fn default() -> Self {
        Self {
            agent_root: None,
            agent_command: None,
            agents: AgentOptions::default(),
            // Must match `default_true` above, or a struct-built default would
            // disagree with a deserialized one.
            agent_mcp_injection: true,
            agent_mcp_args: None,
            legacy_task_provider: None,
            legacy_spec_repo: None,
            legacy_specs: None,
            legacy_knowledge: None,
        }
    }
}

/// Linear, which was the only provider before the choice existed — so a
/// settings file written then keeps behaving exactly as it did.
fn default_task_provider() -> String {
    "linear".to_string()
}

/// Per-agent launch options, by the agents okena knows.
///
/// Every option starts unset, and unset adds nothing to the agent's argv: the
/// agent's own config decides, as it did before these existed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentOptions {
    #[serde(default, skip_serializing_if = "ClaudeOptions::is_unset")]
    pub claude: ClaudeOptions,
    #[serde(default, skip_serializing_if = "CopilotOptions::is_unset")]
    pub copilot: CopilotOptions,
    #[serde(default, skip_serializing_if = "CodexOptions::is_unset")]
    pub codex: CodexOptions,
    #[serde(default, skip_serializing_if = "OpenCodeOptions::is_unset")]
    pub opencode: OpenCodeOptions,
}

impl AgentOptions {
    pub fn is_unset(&self) -> bool {
        self.claude.is_unset()
            && self.copilot.is_unset()
            && self.codex.is_unset()
            && self.opencode.is_unset()
    }
}

/// Claude Code's `--permission-mode` values, spelled as the CLI takes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClaudePermissionMode {
    #[serde(rename = "manual")]
    Manual,
    #[serde(rename = "acceptEdits")]
    AcceptEdits,
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "plan")]
    Plan,
    #[serde(rename = "dontAsk")]
    DontAsk,
    #[serde(rename = "bypassPermissions")]
    BypassPermissions,
}

impl ClaudePermissionMode {
    pub const ALL: &[ClaudePermissionMode] = &[
        ClaudePermissionMode::Manual,
        ClaudePermissionMode::AcceptEdits,
        ClaudePermissionMode::Auto,
        ClaudePermissionMode::Plan,
        ClaudePermissionMode::DontAsk,
        ClaudePermissionMode::BypassPermissions,
    ];

    /// The value `--permission-mode` takes.
    pub fn cli_value(self) -> &'static str {
        match self {
            ClaudePermissionMode::Manual => "manual",
            ClaudePermissionMode::AcceptEdits => "acceptEdits",
            ClaudePermissionMode::Auto => "auto",
            ClaudePermissionMode::Plan => "plan",
            ClaudePermissionMode::DontAsk => "dontAsk",
            ClaudePermissionMode::BypassPermissions => "bypassPermissions",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeOptions {
    /// `--permission-mode`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<ClaudePermissionMode>,
    /// `--dangerously-skip-permissions`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skip_permissions: bool,
    /// Passed as given, one argument each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<String>,
}

impl ClaudeOptions {
    pub fn is_unset(&self) -> bool {
        *self == Self::default()
    }
}

/// Copilot CLI's `--mode` values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CopilotMode {
    Interactive,
    Plan,
    Autopilot,
}

impl CopilotMode {
    pub const ALL: &[CopilotMode] = &[
        CopilotMode::Interactive,
        CopilotMode::Plan,
        CopilotMode::Autopilot,
    ];

    /// The value `--mode` takes.
    pub fn cli_value(self) -> &'static str {
        match self {
            CopilotMode::Interactive => "interactive",
            CopilotMode::Plan => "plan",
            CopilotMode::Autopilot => "autopilot",
        }
    }
}

/// What Copilot CLI may do without asking.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CopilotToolPermissions {
    /// `--allow-all-tools`: tools run without confirmation.
    AllowAllTools,
    /// `--allow-all`: tools, paths and URLs.
    AllowAll,
}

impl CopilotToolPermissions {
    pub const ALL: &[CopilotToolPermissions] = &[
        CopilotToolPermissions::AllowAllTools,
        CopilotToolPermissions::AllowAll,
    ];

    pub fn flag(self) -> &'static str {
        match self {
            CopilotToolPermissions::AllowAllTools => "--allow-all-tools",
            CopilotToolPermissions::AllowAll => "--allow-all",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopilotOptions {
    /// `--mode`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<CopilotMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_permissions: Option<CopilotToolPermissions>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<String>,
}

impl CopilotOptions {
    pub fn is_unset(&self) -> bool {
        *self == Self::default()
    }
}

/// How far Codex may go without asking.
///
/// Spelled with `--sandbox` and `--ask-for-approval` rather than
/// `--full-auto`, which current Codex no longer defines — an unknown flag
/// stops the agent from starting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodexApprovals {
    /// `--sandbox workspace-write --ask-for-approval on-request`.
    Auto,
    /// `--dangerously-bypass-approvals-and-sandbox`.
    Bypass,
}

impl CodexApprovals {
    pub const ALL: &[CodexApprovals] = &[CodexApprovals::Auto, CodexApprovals::Bypass];

    pub fn args(self) -> &'static [&'static str] {
        match self {
            CodexApprovals::Auto => &[
                "--sandbox",
                "workspace-write",
                "--ask-for-approval",
                "on-request",
            ],
            CodexApprovals::Bypass => &["--dangerously-bypass-approvals-and-sandbox"],
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approvals: Option<CodexApprovals>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<String>,
}

impl CodexOptions {
    pub fn is_unset(&self) -> bool {
        *self == Self::default()
    }
}

/// OpenCode (`opencode`) launch options.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeOptions {
    /// `--auto`: approve every permission its config does not deny.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_approve: bool,
    /// The model a launch runs on when neither its brief's template nor the
    /// person's pick names one, as `provider/model`. Unset leaves it to
    /// OpenCode's own config. Handed over through `OPENCODE_CONFIG_CONTENT`:
    /// OpenCode's TUI has no model flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<String>,
}

impl OpenCodeOptions {
    pub fn is_unset(&self) -> bool {
        *self == Self::default()
    }
}

/// Configuration for worktree creation and close defaults
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorktreeConfig {
    /// Path template for new worktrees.
    /// Supports relative paths (resolved from project dir). Variables: {repo} = repo folder name, {branch} = branch name
    #[serde(default = "default_worktree_path_template")]
    pub path_template: String,
    /// Default: enable merge on close
    #[serde(default)]
    pub default_merge: bool,
    /// Default: enable stash on close
    #[serde(default)]
    pub default_stash: bool,
    /// Default: enable fetch on close
    #[serde(default = "default_true")]
    pub default_fetch: bool,
    /// Default: enable push on close
    #[serde(default)]
    pub default_push: bool,
    /// Default: enable delete branch on close
    #[serde(default)]
    pub default_delete_branch: bool,
    /// Add worktrees created outside Okena (a terminal, Claude Code, a script)
    /// to the sidebar under their parent project. Opt-in: off by default.
    #[serde(default)]
    pub auto_track: bool,
    /// Worktrees discovery leaves alone. Globs over the checkout path relative
    /// to the repository root, or over the absolute path for a checkout outside
    /// it; `*` stays within one path segment, `**` spans several.
    #[serde(default = "default_auto_track_ignore")]
    pub auto_track_ignore: Vec<String>,
    /// Focusing a project also shows the worktrees hidden from the overview
    /// (eye off). Default: false — the zoom lists only the visible ones.
    #[serde(default)]
    pub show_hidden_when_focused: bool,
}

impl Default for WorktreeConfig {
    fn default() -> Self {
        Self {
            path_template: default_worktree_path_template(),
            default_merge: false,
            default_stash: false,
            default_fetch: true,
            default_push: false,
            default_delete_branch: false,
            auto_track: false,
            auto_track_ignore: default_auto_track_ignore(),
            show_hidden_when_focused: false,
        }
    }
}

/// Claude Code's subagent worktrees: one per isolated subagent, many per
/// session, and removed by Claude itself when the subagent leaves no changes.
/// Its session worktrees (`claude -w <name>`) live next to them and are kept.
fn default_auto_track_ignore() -> Vec<String> {
    vec![".claude/worktrees/agent-*".to_string()]
}

fn default_worktree_path_template() -> String {
    "../{repo}-wt/{branch}".to_string()
}

fn default_true() -> bool {
    true
}

/// Native desktop notifications for background-terminal activity.
///
/// Opt-in: the whole feature is off until `enabled` is turned on. The
/// per-source flags then choose which events raise a notification. None of
/// these fire for the pane the user is actively looking at (the focused pane
/// in a foreground window).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NotificationSettings {
    /// Master switch. Off by default — the feature is opt-in.
    #[serde(default)]
    pub enabled: bool,
    /// Raise a notification for `OSC 9` / `OSC 777` terminal alerts
    /// (e.g. `printf '\033]9;done\007'`, Claude Code's "waiting for input").
    #[serde(default = "default_true")]
    pub osc: bool,
    /// Raise a notification when a background terminal rings the bell (BEL).
    #[serde(default = "default_true")]
    pub bell: bool,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            osc: true,
            bell: true,
        }
    }
}

/// Window state for a detached overlay (windowed / maximized / fullscreen).
/// The bounds in `DetachedWindowBounds` are the *restore* bounds — what the
/// window snaps back to when leaving maximized or fullscreen mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DetachedWindowState {
    #[default]
    Windowed,
    Maximized,
    Fullscreen,
}

/// Last-used bounds of a detached overlay window. Persisted so the window
/// reopens at the same position, size, and state (incl. maximized/fullscreen)
/// instead of resetting to a small default each time.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct DetachedWindowBounds {
    pub origin_x: f32,
    pub origin_y: f32,
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub state: DetachedWindowState,
}

/// Default sidebar width in pixels.
pub const DEFAULT_SIDEBAR_WIDTH: f32 = 250.0;
/// Minimum sidebar width in pixels.
pub const MIN_SIDEBAR_WIDTH: f32 = 150.0;
/// Maximum sidebar width in pixels.
pub const MAX_SIDEBAR_WIDTH: f32 = 500.0;

fn default_sidebar_width() -> f32 {
    DEFAULT_SIDEBAR_WIDTH
}

/// File finder filter preferences.
///
/// Persisted default for the "Go to File" dialog's gitignore toggle. The
/// dialog initializes from this value and writes back to it when the user
/// toggles the filter, so the last-used state is also the default for
/// future opens.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FileFinderSettings {
    /// Include files matched by .gitignore / git exclude rules.
    #[serde(default)]
    pub show_ignored: bool,
}

/// How the sidebar lays out projects that live on remote daemons.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RemoteSidebarLayout {
    /// One list: remote projects interleave with local ones in `project_order`.
    #[default]
    Mixed,
    /// A LOCAL section first, then one section per connected remote host.
    Separate,
}

impl RemoteSidebarLayout {
    pub fn display_name(self) -> &'static str {
        match self {
            RemoteSidebarLayout::Mixed => "Mixed",
            RemoteSidebarLayout::Separate => "Separate",
        }
    }

    pub fn all_variants() -> &'static [RemoteSidebarLayout] {
        &[RemoteSidebarLayout::Mixed, RemoteSidebarLayout::Separate]
    }

    pub fn is_separate(self) -> bool {
        self == RemoteSidebarLayout::Separate
    }
}

/// How (whether) the sidebar shows each host's CPU / memory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostStatsStyle {
    #[default]
    Off,
    /// `CPU 41%  MEM 72%` in the status bar's colours.
    Text,
    /// `CPU` / `MEM` labels with a small vertical gauge each.
    Gauge,
}

impl HostStatsStyle {
    pub fn display_name(self) -> &'static str {
        match self {
            HostStatsStyle::Off => "Off",
            HostStatsStyle::Text => "Text",
            HostStatsStyle::Gauge => "Gauge",
        }
    }

    pub fn all_variants() -> &'static [HostStatsStyle] {
        &[
            HostStatsStyle::Off,
            HostStatsStyle::Text,
            HostStatsStyle::Gauge,
        ]
    }

    pub fn is_on(self) -> bool {
        self != HostStatsStyle::Off
    }
}

/// Sidebar settings
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SidebarSettings {
    /// Whether the sidebar is open
    #[serde(default)]
    pub is_open: bool,
    /// Whether auto-hide mode is enabled
    #[serde(default)]
    pub auto_hide: bool,
    /// Sidebar width in pixels
    #[serde(default = "default_sidebar_width")]
    pub width: f32,
    /// Mixed (default) or one section per host — see [`RemoteSidebarLayout`].
    #[serde(default)]
    pub remote_layout: RemoteSidebarLayout,
    /// CPU / memory of the local machine and each remote host in the sidebar
    /// (host rows in Separate layout, connection rows otherwise).
    #[serde(default)]
    pub host_stats: HostStatsStyle,
    /// What the ring before a worktree row shows — see [`WorktreeMarker`].
    #[serde(default)]
    pub worktree_marker: WorktreeMarker,
    /// Draw a thin guide in the parent's colour down an expanded family.
    #[serde(default)]
    pub worktree_guide: bool,
    /// Ring a bell on a worktree row while any of its terminals has an unseen
    /// bell or notification, so a finished agent shows without expanding it.
    #[serde(default)]
    pub worktree_attention: bool,
    /// Show the cross-project AGENTS section in the sidebar. Default: true.
    #[serde(default = "default_sidebar_show_agents")]
    pub show_agents: bool,
}

fn default_sidebar_show_agents() -> bool {
    true
}

impl Default for SidebarSettings {
    fn default() -> Self {
        Self {
            is_open: false,
            auto_hide: false,
            width: DEFAULT_SIDEBAR_WIDTH,
            remote_layout: RemoteSidebarLayout::default(),
            host_stats: HostStatsStyle::default(),
            worktree_marker: WorktreeMarker::default(),
            worktree_guide: false,
            worktree_attention: false,
            show_agents: default_sidebar_show_agents(),
        }
    }
}

/// Default width of the Library's file sidebar, in pixels — the
/// width both views were fixed at before it could be dragged.
pub const DEFAULT_HARNESS_FILES_WIDTH: f32 = 280.0;

fn default_harness_files_width() -> f32 {
    DEFAULT_HARNESS_FILES_WIDTH
}

/// The Library's file sidebar: whether it is
/// open, and how wide.
///
/// One setting for both, not one each: they are the same sidebar over
/// different roots, so a width you settled on in one is the width you want in
/// the other. Width shares the main sidebar's bounds
/// ([`MIN_SIDEBAR_WIDTH`]..[`MAX_SIDEBAR_WIDTH`]).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct HarnessFilesSettings {
    /// Open by default: a fresh view must show the roots it is about, and a
    /// document with nothing to open it from is a dead end.
    #[serde(default = "default_true")]
    pub is_open: bool,
    #[serde(default = "default_harness_files_width")]
    pub width: f32,
}

impl Default for HarnessFilesSettings {
    fn default() -> Self {
        Self {
            is_open: true,
            width: DEFAULT_HARNESS_FILES_WIDTH,
        }
    }
}

impl HarnessFilesSettings {
    /// Hold a width inside the bounds the sidebar may take.
    pub fn clamp_width(width: f32) -> f32 {
        // A NaN out of a drag would otherwise pass `clamp` straight through
        // and lay the sidebar out as nothing.
        if width.is_nan() {
            return DEFAULT_HARNESS_FILES_WIDTH;
        }
        width.clamp(MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH)
    }
}

/// Status bar appearance.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StatusBarSettings {
    /// How much text the bar spells out — see [`StatusBarStyle`].
    #[serde(default)]
    pub style: StatusBarStyle,
    /// Draw CPU/MEM as a short history graph instead of a single-value bar.
    #[serde(default = "default_status_bar_metrics_graph")]
    pub metrics_graph: bool,
    /// Show the CPU/MEM readout in the status bar at all.
    #[serde(default = "default_status_bar_show_metrics")]
    pub show_metrics: bool,
}

impl Default for StatusBarSettings {
    fn default() -> Self {
        Self {
            style: StatusBarStyle::default(),
            metrics_graph: default_status_bar_metrics_graph(),
            show_metrics: default_status_bar_show_metrics(),
        }
    }
}

fn default_status_bar_show_metrics() -> bool {
    true
}

fn default_status_bar_metrics_graph() -> bool {
    true
}

/// Status board: the columns a project or worktree can be sorted into.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StatusBoardSettings {
    /// Master switch. Off (the default) hides every status surface: the
    /// Lanes view, the pill in column headers, the Status entry in the
    /// project menu, the sidebar captions and the columns editor.
    #[serde(default)]
    pub enabled: bool,
    /// Ordered columns. Ids are stable; names are free to change.
    #[serde(default = "default_board_columns")]
    pub columns: Vec<BoardColumn>,
    /// Colour of the "No status" group (lane spine, sidebar caption).
    /// `Default` (the default) draws it grey.
    #[serde(default, skip_serializing_if = "is_default_folder_color")]
    pub no_status_color: okena_core::theme::FolderColor,
    /// Where the "No status" group stands among the columns: the number of
    /// columns before it. `None` (the default) puts it last. Read through
    /// [`Self::no_status_index`], which clamps a stale value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_status_position: Option<usize>,
}

fn is_default_folder_color(color: &okena_core::theme::FolderColor) -> bool {
    *color == okena_core::theme::FolderColor::Default
}

impl Default for StatusBoardSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            columns: default_board_columns(),
            no_status_color: okena_core::theme::FolderColor::Default,
            no_status_position: None,
        }
    }
}

impl StatusBoardSettings {
    /// The board as the state snapshot carries it, so a client resolves this
    /// daemon's status ids against this daemon's columns.
    pub fn to_api(&self) -> okena_core::api::ApiStatusBoard {
        okena_core::api::ApiStatusBoard {
            enabled: self.enabled,
            columns: self.columns.clone(),
            no_status_color: self.no_status_color,
            no_status_at: self.no_status_index(),
        }
    }

    /// The column a status id refers to, if it still exists.
    pub fn column(&self, id: &str) -> Option<&BoardColumn> {
        self.columns.iter().find(|c| c.id == id)
    }

    /// Append a column named `name` and return its id. The id is a fresh
    /// UUID, never derived from the name: a removed column's id stays on its
    /// projects, and a new column must not pick those statuses back up.
    pub fn add_column(&mut self, name: &str) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        self.columns.push(BoardColumn::new(id.clone(), name));
        id
    }

    /// Rename a column, keeping its id (and every project's status). Returns
    /// whether anything changed.
    pub fn rename_column(&mut self, id: &str, name: String) -> bool {
        match self.columns.iter_mut().find(|c| c.id == id) {
            Some(column) if column.name != name => {
                column.name = name;
                true
            }
            _ => false,
        }
    }

    /// Recolour a column. Returns whether anything changed.
    pub fn set_column_color(&mut self, id: &str, color: okena_core::theme::FolderColor) -> bool {
        match self.columns.iter_mut().find(|c| c.id == id) {
            Some(column) if column.color != color => {
                column.color = color;
                true
            }
            _ => false,
        }
    }

    /// Remove a column. Projects in it keep their status id and render as
    /// unassigned until they are re-sorted. "No status" keeps its neighbours.
    /// Returns whether it existed.
    pub fn remove_column(&mut self, id: &str) -> bool {
        let Some(index) = self.columns.iter().position(|c| c.id == id) else {
            return false;
        };
        let no_status = self.no_status_index();
        self.columns.remove(index);
        if index < no_status {
            self.set_no_status_index(no_status - 1);
        } else {
            self.set_no_status_index(no_status);
        }
        true
    }

    /// The number of columns before the "No status" group: where it stands
    /// in the board order. Always within `0..=columns.len()`.
    pub fn no_status_index(&self) -> usize {
        self.no_status_position
            .map_or(self.columns.len(), |at| at.min(self.columns.len()))
    }

    /// Put "No status" after `index` columns (clamped). Stored as `None` at
    /// the end, so it stays last while columns are added. Returns whether
    /// the order changed.
    pub fn set_no_status_index(&mut self, index: usize) -> bool {
        let before = self.no_status_index();
        let index = index.min(self.columns.len());
        self.no_status_position = (index < self.columns.len()).then_some(index);
        index != before
    }

    /// Move a column, or "No status" (`None`), one step up (`delta < 0`) or
    /// down in the board order, the order the settings list shows: columns
    /// with "No status" among them. Stepping past "No status" moves it
    /// instead of reordering columns. Returns whether anything changed.
    pub fn step_in_board_order(&mut self, id: Option<&str>, delta: i32) -> bool {
        let no_status = self.no_status_index();
        let Some(id) = id else {
            let Some(to) = no_status.checked_add_signed(delta as isize) else {
                return false;
            };
            return to <= self.columns.len() && self.set_no_status_index(to);
        };
        let Some(index) = self.columns.iter().position(|c| c.id == id) else {
            return false;
        };
        // The column's slot in the board order, then its neighbour's.
        let slot = index + usize::from(index >= no_status);
        let Some(neighbour) = slot.checked_add_signed(delta.signum() as isize) else {
            return false;
        };
        if neighbour > self.columns.len() {
            return false;
        }
        if neighbour == no_status {
            // Swap with "No status": the columns keep their order.
            return self.set_no_status_index(if delta < 0 {
                no_status + 1
            } else {
                no_status - 1
            });
        }
        let to = neighbour - usize::from(neighbour > no_status);
        self.move_column(id, to)
    }

    /// Move a column to position `to` (0-based), shifting the ones between.
    /// Returns whether anything changed; an unknown id or a position past the
    /// end changes nothing.
    pub fn move_column(&mut self, id: &str, to: usize) -> bool {
        let Some(from) = self.columns.iter().position(|c| c.id == id) else {
            return false;
        };
        if from == to || to >= self.columns.len() {
            return false;
        }
        let column = self.columns.remove(from);
        self.columns.insert(to, column);
        true
    }
}

/// Current settings schema version - increment when making breaking changes
pub const SETTINGS_VERSION: u32 = 6;

/// User-defined command offered when opening an interactive terminal.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StartPageButton {
    pub name: String,
    pub command: String,
    pub shell: Option<okena_core::shell::ShellType>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub run_directly: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shortcut: Option<String>,
}

mod start_page;
pub use start_page::parse_direct_command;

/// `settings.secrets`: how the daemon fetches secret files.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretsSettings {
    /// A Python interpreter that can import the `onepassword` SDK, tried
    /// before the built-in candidates when the `op` CLI is not on `PATH`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub python: Option<String>,
}

impl SecretsSettings {
    /// Left out of `settings.json` while nothing is set.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// What this machine does with wireframes (`docs/reference/wireframes.md`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireframeSettings {
    /// Post a wireframe on its tickets when a person approves it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub share_on_approve: bool,
}

impl WireframeSettings {
    /// Left out of `settings.json` while nothing is set.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Where this machine's test environments are reached.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestEnvSettings {
    /// The host a person's browser reaches this machine at, in links
    /// (`{{host}}`): `devbox-<name>-code` on a devbox. Unset: `localhost`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The address dev servers are told to listen on (`{{bind_host}}`).
    /// Unset: `127.0.0.1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind_host: Option<String>,
    /// The ports test environments are given. Unset: 47000-49999 when
    /// `worktree_ports` holds it (clear of the ports repositories hand out
    /// per worktree from its bottom), else the top quarter of
    /// `worktree_ports` (`okena_core::test_env::test_env_ports`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ports: Option<okena_core::worktree_setup::PortRange>,
}

impl TestEnvSettings {
    /// Left out of `settings.json` while nothing is set.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn host(&self) -> String {
        self.host
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .unwrap_or("localhost")
            .to_string()
    }

    pub fn bind_host(&self) -> String {
        self.bind_host
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .unwrap_or("127.0.0.1")
            .to_string()
    }
}

/// App settings (persisted separately from workspace)
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppSettings {
    /// Settings schema version for migration support
    #[serde(default = "default_settings_version")]
    pub version: u32,

    /// The spaces this profile holds, in selector order, Default first.
    ///
    /// Never empty in a loaded `AppSettings` — [`AppSettings::ensure_spaces`]
    /// runs on every path that produces one, and builds Default out of the
    /// legacy `harness` fields for a profile that predates spaces.
    #[serde(default)]
    pub spaces: Vec<SpaceData>,

    /// Which space is showing. The active space belongs to the profile, not to
    /// a window or a client: switching it anywhere switches it everywhere, and
    /// it is the same after a restart.
    #[serde(default = "default_active_space")]
    pub active_space: String,

    #[serde(default)]
    pub theme_mode: ThemeMode,
    /// Custom theme file stem (e.g. "example-theme" for themes/example-theme.json).
    /// Only used when `theme_mode` is `Custom`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_theme_id: Option<String>,
    /// Name of the currently active session (None = default workspace.json)
    #[serde(default)]
    pub active_session: Option<String>,
    /// Sidebar settings
    #[serde(default)]
    pub sidebar: SidebarSettings,

    /// The Library file sidebar's open state and width.
    #[serde(default)]
    pub harness_files: HarnessFilesSettings,
    /// Status board: master switch and columns.
    #[serde(default)]
    pub status_board: StatusBoardSettings,
    /// Whether to show border around focused terminal
    #[serde(default = "default_show_focused_border")]
    pub show_focused_border: bool,
    /// The last version whose What's New the user opened (or the version that
    /// was running when the feature first appeared). `None` until then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whats_new_seen_version: Option<String>,
    /// Post a "see what's new" toast on the first start after an update.
    #[serde(default = "default_true")]
    pub show_whats_new_after_update: bool,
    /// Agent panel actions pinned beside its ⋯ menu as buttons, by menu entry
    /// id (`studio`, `resume`, `start`, `stop`, `close`, `delete`); at most
    /// [`MAX_AGENT_PANEL_PINS`]. An action that does not apply to a session
    /// right now is left out of its row.
    #[serde(default = "default_agent_panel_pins")]
    pub agent_panel_pins: Vec<String>,
    /// Tint project backgrounds with the folder color
    #[serde(default)]
    pub color_tinted_background: bool,

    // Font settings
    /// Terminal font size (default: 14.0)
    #[serde(
        default = "default_font_size",
        deserialize_with = "deserialize_font_size"
    )]
    pub font_size: f32,
    /// Terminal font family (default: "JetBrains Mono")
    #[serde(default = "default_font_family")]
    pub font_family: String,
    /// Line height multiplier (default: 1.3)
    #[serde(
        default = "default_line_height",
        deserialize_with = "deserialize_line_height"
    )]
    pub line_height: f32,
    /// UI font size for panels/dialogs (default: 13.0)
    #[serde(
        default = "default_ui_font_size",
        deserialize_with = "deserialize_ui_font_size"
    )]
    pub ui_font_size: f32,
    /// UI font family (default: system UI font)
    #[serde(default = "default_ui_font_family")]
    pub ui_font_family: String,
    /// File viewer/diff viewer font size (default: 12.0)
    #[serde(
        default = "default_file_font_size",
        deserialize_with = "deserialize_ui_font_size"
    )]
    pub file_font_size: f32,
    /// File viewer/diff viewer font family (default: "JetBrains Mono")
    #[serde(default = "default_file_font_family")]
    pub file_font_family: String,
    #[serde(
        default = "default_file_line_height",
        deserialize_with = "deserialize_line_height"
    )]
    pub file_line_height: f32,

    // Terminal settings
    /// Cursor shape: Block, Bar, or Underline (default: Block)
    #[serde(default)]
    pub cursor_style: CursorShape,
    /// Enable cursor blinking (default: false)
    #[serde(default = "default_cursor_blink")]
    pub cursor_blink: bool,
    /// Number of scrollback lines (default: 10000, clamped to
    /// `MIN_SCROLLBACK_LINES..=MAX_SCROLLBACK_LINES` on every parse)
    #[serde(
        default = "default_scrollback_lines",
        deserialize_with = "deserialize_scrollback_lines"
    )]
    pub scrollback_lines: u32,
    /// Grace period, in seconds, before a *busy* terminal (one with a running
    /// foreground process) is actually killed when closed. During this window
    /// the pane is removed but the PTY keeps running and a toast offers "Undo".
    /// `0` disables the feature entirely (close kills immediately, as before).
    #[serde(
        default = "default_terminal_close_grace_secs",
        deserialize_with = "deserialize_terminal_close_grace_secs"
    )]
    pub terminal_close_grace_secs: u32,

    // Shell settings
    /// Default shell type for new terminals
    #[serde(default)]
    pub default_shell: ShellType,
    #[serde(default)]
    pub show_start_page: bool,
    #[serde(default)]
    pub start_page_buttons: Vec<StartPageButton>,
    /// Show shell selector in terminal header (default: false)
    #[serde(default)]
    pub show_shell_selector: bool,
    /// Hide the terminal header for standalone, non-fullscreen terminals.
    /// A real tab group always keeps its header visible (default: false).
    #[serde(default)]
    pub auto_hide_single_terminal_header: bool,
    /// Draw the terminal's name over every pane that does not have focus
    /// (default: false).
    #[serde(default)]
    pub show_terminal_name_when_inactive: bool,
    /// Reflect the active terminal name in the native desktop window title.
    #[serde(default)]
    pub show_active_terminal_title: bool,

    // Session persistence settings
    /// Session backend for terminal persistence (tmux/screen/none/auto)
    #[serde(default)]
    pub session_backend: SessionBackend,
    /// Memory limits of the systemd user scope each new pane runs in (Linux;
    /// elsewhere, or without a user manager, panes start unconfined).
    #[serde(default)]
    pub pane_memory: PaneMemoryLimits,
    /// Automatically resume a pane's AI agent session (e.g. `claude --resume
    /// <id>`) on restore, when one was captured before the restart. Opt-in
    /// (default off). When off, the captured session is still persisted and
    /// re-attached to the restored pane — just not auto-run.
    ///
    /// Applies when the pane comes back **without** its process, i.e. under
    /// `session_backend = none`, where the daemon runs the resume as the pane's
    /// startup command. With a session backend the pane re-attaches to a live
    /// session whose agent is (still) running, so nothing is resumed.
    #[serde(default)]
    pub auto_resume_agent_sessions: bool,
    /// Reveal a newly opened desktop terminal in its window's sidebar.
    #[serde(default)]
    pub expand_terminal_list_on_open: bool,
    /// Claude remote: let other clients (phone, web) follow and steer `claude`
    /// sessions in panes. When on, new panes get a `BUN_OPTIONS` preload that
    /// adds Okena's hooks (and the MCP channel, see `claude_remote_channel`)
    /// to every interactive `claude`. Opt-in (default off). Unix only.
    #[serde(default)]
    pub claude_remote: bool,
    /// With `claude_remote` on, also load Okena's MCP channel so remote prompts
    /// reach Claude while it works. Claude shows a confirmation dialog for it
    /// on every start; when off, prompts are typed into the idle terminal.
    #[serde(default = "default_true")]
    pub claude_remote_channel: bool,
    /// Route `claude` in new terminals through the per-profile AI proxy, which
    /// spreads requests over the accounts added in Settings → AI Proxy.
    #[serde(default)]
    pub ai_proxy_enabled: bool,

    // File opener settings
    /// Editor command to open file paths (e.g. "code", "cursor", "zed", "subl", "vim")
    /// Empty string = use system default (open/xdg-open/start)
    #[serde(default = "default_file_opener")]
    pub file_opener: String,

    /// Close the file viewer (modal or detached window) after its
    /// "Open externally" button hands the file to the editor. Default: false.
    #[serde(default)]
    pub close_file_viewer_on_open_externally: bool,

    /// Global lifecycle hooks (can be overridden per-project)
    #[serde(default)]
    pub hooks: HooksConfig,

    /// Diff viewer display mode (unified or side-by-side)
    #[serde(default)]
    pub diff_view_mode: DiffViewMode,

    /// Enable remote control server (default: false)
    #[serde(default)]
    pub remote_server_enabled: bool,

    /// Listen address for the remote server (default: "127.0.0.1")
    #[serde(default = "default_remote_listen_address")]
    pub remote_listen_address: String,

    /// Serve the remote control server over TLS (https/wss) using a persisted
    /// self-signed certificate. Clients pin the cert fingerprint on pairing.
    /// Default ON (including existing configs missing the key). TLS is only
    /// activated when the daemon exposes a non-loopback listener; loopback-only
    /// daemons continue serving plain HTTP.
    #[serde(default = "default_true")]
    pub remote_tls_enabled: bool,

    /// Minimum project column width in pixels (default: 400)
    #[serde(default = "default_min_column_width")]
    pub min_column_width: f32,

    /// Minimum tile width in pixels in the grid project layout (default: 600).
    /// Decides how many tiles fit side by side.
    #[serde(default = "default_min_tile_width")]
    pub min_tile_width: f32,

    /// Minimum tile height in pixels in the grid project layout (default: 300).
    /// The grid scrolls vertically once its rows no longer fit.
    #[serde(default = "default_min_tile_height")]
    pub min_tile_height: f32,

    /// Whether to ignore whitespace changes in diff viewer
    #[serde(default)]
    pub diff_ignore_whitespace: bool,
    /// Whether long lines wrap in diff viewer
    #[serde(default)]
    pub diff_wrap_lines: bool,

    /// Whether the per-line git blame gutter is shown in the file viewer.
    #[serde(default)]
    pub blame_visible: bool,

    /// When true, file viewer / diff viewer (and other detachable overlays)
    /// open directly in a separate OS window instead of as a modal.
    #[serde(default)]
    pub detached_overlays_by_default: bool,

    /// When true, terminal output repaints main and extra windows without OS
    /// focus at most 10 times a second. The focused window and detached
    /// terminal windows keep their full frame rate.
    #[serde(default)]
    pub cap_unfocused_window_fps: bool,

    /// When true, the overview drops unpinned projects that have no terminal
    /// (e.g. after their last one closed). The sidebar still lists them, and
    /// the per-window hidden set is left untouched.
    #[serde(default)]
    pub hide_projects_without_terminals: bool,

    /// Last bounds used by a detached overlay window. Restored on next open
    /// so the window doesn't reset to a small default each time.
    #[serde(default)]
    pub detached_overlay_bounds: Option<DetachedWindowBounds>,

    /// Legacy: auto_update_enabled flag. Migrated to enabled_extensions.
    #[serde(default = "default_auto_update_enabled", skip_serializing)]
    auto_update_enabled: bool,

    /// Set of enabled extension IDs (replaces per-extension bool flags).
    #[serde(default)]
    pub enabled_extensions: HashSet<String>,

    /// Per-extension settings (keyed by extension ID).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub extension_settings: HashMap<String, serde_json::Value>,

    /// Legacy: Claude Code integration flag. Migrated to enabled_extensions.
    #[serde(default, skip_serializing)]
    claude_code_integration: bool,

    /// Legacy: Codex integration flag. Migrated to enabled_extensions.
    #[serde(default, skip_serializing)]
    codex_integration: bool,

    /// Idle timeout in seconds for "waiting for input" detection (default: 5, 0 = disabled)
    #[serde(default = "default_idle_timeout_secs")]
    pub idle_timeout_secs: u32,

    /// Worktree creation and close defaults
    #[serde(default)]
    pub worktree: WorktreeConfig,

    /// The ports a worktree setup hands out (`docs/reference/worktrees.md`),
    /// both ends included. Per machine: one port belongs to one worktree.
    #[serde(
        default,
        skip_serializing_if = "okena_core::worktree_setup::PortRange::is_default"
    )]
    pub worktree_ports: okena_core::worktree_setup::PortRange,

    /// How secret files are fetched (`docs/reference/worktrees.md`). Holds no
    /// secret: the 1Password token is a daemon secret, never a setting.
    #[serde(default, skip_serializing_if = "SecretsSettings::is_default")]
    pub secrets: SecretsSettings,

    /// Where this machine's test environments are reached
    /// (`docs/reference/test-environments.md`). Per machine.
    #[serde(default, skip_serializing_if = "TestEnvSettings::is_default")]
    pub test_env: TestEnvSettings,

    /// What this machine does with wireframes: share on approval.
    #[serde(default, skip_serializing_if = "WireframeSettings::is_default")]
    pub wireframes: WireframeSettings,

    /// Engineering-harness defaults (agent session root).
    #[serde(default)]
    pub harness: HarnessConfig,

    /// GitHub Enterprise hosts to treat as GitHub, beyond github.com, GHE.com
    /// tenants, the hosts gh is logged into and `GH_HOST` — e.g.
    /// `github.acme.corp`. Their repos get PR and CI status like github.com.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub github_enterprise_hosts: Vec<String>,

    /// Path to the `gh` binary, or a directory holding it. Unset looks gh up
    /// on `PATH` and then where Homebrew and user installs put it — okena
    /// started from the Dock does not see a shell's `PATH`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gh_path: Option<String>,

    /// Scheduled and triggered agent runs, the Linear label intake, PR
    /// auto-approve and Slack notifications, run by the daemon
    /// (`docs/reference/automations.md`).
    #[serde(default)]
    pub automations: okena_automations::AutomationsConfig,

    /// Joining machines over SSH (`docs/reference/remote.md` § Machines over
    /// SSH): the repository okena is built from on the box.
    #[serde(
        default,
        skip_serializing_if = "okena_core::machines::MachinesSettings::is_default"
    )]
    pub machines: okena_core::machines::MachinesSettings,

    /// Saved remote connections for the client feature
    #[serde(default)]
    pub remote_connections: Vec<RemoteConnectionConfig>,

    /// When true, Ctrl+C in a terminal pane copies the active selection (and clears it)
    /// instead of sending SIGINT. Ctrl+C without a selection still sends SIGINT.
    /// Ctrl+Shift+C continues to copy unconditionally regardless of this setting.
    /// Default: false (Ctrl+C always sends SIGINT — matches GNOME Terminal / Kitty).
    #[serde(default)]
    pub terminal_ctrl_c_copies_selection: bool,

    /// When true, right-click always opens Okena's terminal context menu, even
    /// while the running app has requested mouse reporting. Agent TUIs (Claude
    /// Code, Codex) keep the mouse grabbed, which otherwise swallows the menu.
    /// Default: true (matches GNOME Terminal / iTerm2 / WezTerm).
    #[serde(default = "default_true")]
    pub terminal_right_click_opens_menu: bool,

    /// When true, a left-button *drag* selects text in Okena even while the app
    /// has requested mouse reporting; a plain click is still forwarded to the
    /// app (delivered on release, once it is known not to be a drag).
    /// Default: false — apps that use drag themselves (tmux pane resize, vim
    /// visual mode) would otherwise lose it. Shift+drag selects either way.
    #[serde(default)]
    pub terminal_drag_selects_in_mouse_mode: bool,

    /// When true, double-click selects a word (and triple-click a line) even
    /// while the app has requested mouse reporting. The app still receives the
    /// first click of the gesture; the second and third are kept here, so no
    /// click has to wait on a double-click timeout.
    /// Default: false — the app sees one click where the user made two.
    #[serde(default)]
    pub terminal_double_click_selects_in_mouse_mode: bool,

    /// macOS only: when true, Option+key sends the Meta escape prefix instead of
    /// composing a character (Option+B is `∫`). Ignored elsewhere, where Alt
    /// already encodes Meta.
    /// Default: false (matches Terminal.app / iTerm2).
    #[serde(default)]
    pub terminal_option_as_meta: bool,

    /// File finder filter preferences. The "Go to File" dialog reads these
    /// when opened and writes them back when the user toggles a filter, so
    /// the last-used state is also the default for future opens.
    #[serde(default)]
    pub file_finder: FileFinderSettings,

    /// Project column header density: compact (single row) or comfortable
    /// (two rows with extended git info).
    #[serde(default)]
    pub header_density: HeaderDensity,

    /// Status bar appearance: how verbose it is, and whether CPU/MEM render
    /// as a history graph.
    #[serde(default)]
    pub status_bar: StatusBarSettings,

    /// Native desktop notifications for background-terminal activity
    /// (OSC 9/777 alerts and the bell). Opt-in — see [`NotificationSettings`].
    #[serde(default)]
    pub notifications: NotificationSettings,

    /// Allow terminal apps to READ the system clipboard via OSC 52 (`OSC 52 ; c ; ?`).
    /// Off by default: clipboard read lets a program exfiltrate whatever you have
    /// copied. OSC 52 *write* is always allowed; only read is gated.
    #[serde(default)]
    pub allow_clipboard_read: bool,
}

/// The space returned when a caller reaches for the active one before
/// [`AppSettings::ensure_spaces`] has run — a hand-built `AppSettings` in a
/// test, say. It is a plain Default space, so reading through it behaves the
/// way a profile with no spaces file always did rather than panicking.
static FALLBACK_SPACE: std::sync::LazyLock<SpaceData> = std::sync::LazyLock::new(|| {
    SpaceData::default_space(Some(default_task_provider()), LibraryConfig::default())
});

impl AppSettings {
    /// Put the space list into the shape everything else may assume: Default
    /// exists, Default is first, ids are unique, and `active_space` names one
    /// of them.
    ///
    /// Also the migration. A profile written before spaces has no list at all,
    /// so one is built from the legacy `harness` fields — the same task
    /// backend, the same Specs roots (legacy `spec_repo` folded in), the same
    /// Knowledge settings, now as the Default space's `library`. Everything
    /// that profile had is in Default and nothing moves, which is the whole
    /// promise of the update. (A profile written with spaces but before the
    /// Library is carried over where a space is read:
    /// `okena_core::spaces::SpaceData`.)
    pub fn ensure_spaces(&mut self) {
        if self.spaces.is_empty() {
            let mut specs = self.harness.legacy_specs.take().unwrap_or_default();
            if let Some(repo) = self.harness.legacy_spec_repo.take()
                && !repo.trim().is_empty()
                && !specs.folders.iter().any(|f| f.trim() == repo.trim())
            {
                specs.folders.insert(0, repo.trim().to_string());
            }
            specs.folders.retain(|f| !f.trim().is_empty());
            let library = LibraryConfig {
                knowledge: self.harness.legacy_knowledge.take().unwrap_or_default(),
                spec: specs,
                freeform: FreeformConfig::default(),
            };
            let connection = self
                .harness
                .legacy_task_provider
                .take()
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .or_else(|| Some(default_task_provider()));
            self.spaces
                .push(SpaceData::default_space(connection, library));
        }

        // Default is always there, and always first: Cmd+1 goes to it.
        match self.spaces.iter().position(|s| s.is_default()) {
            Some(0) => {}
            Some(at) => {
                let d = self.spaces.remove(at);
                self.spaces.insert(0, d);
            }
            None => self.spaces.insert(
                0,
                SpaceData::default_space(Some(default_task_provider()), LibraryConfig::default()),
            ),
        }

        // A hand-edited file could name two spaces the same id; the first wins,
        // because dropping the later one is the only choice that keeps every
        // project's `space_id` pointing at what its author meant.
        let mut seen: HashSet<String> = HashSet::new();
        self.spaces.retain(|s| seen.insert(s.id.clone()));

        if !self.spaces.iter().any(|s| s.id == self.active_space) {
            self.active_space = default_active_space();
        }
    }

    /// The space showing. Total: falls back to the first space, then to a
    /// plain Default, so no caller has to handle "there is no space".
    pub fn active_space(&self) -> &SpaceData {
        self.spaces
            .iter()
            .find(|s| s.id == self.active_space)
            .or_else(|| self.spaces.first())
            .unwrap_or(&FALLBACK_SPACE)
    }

    /// The space showing, to edit. Repairs the list first, so this always
    /// hands back something that is really in `spaces`.
    pub fn active_space_mut(&mut self) -> &mut SpaceData {
        self.ensure_spaces();
        let at = self
            .spaces
            .iter()
            .position(|s| s.id == self.active_space)
            .unwrap_or(0);
        &mut self.spaces[at]
    }

    /// One space by id.
    pub fn space(&self, id: &str) -> Option<&SpaceData> {
        self.spaces.iter().find(|s| s.id == id)
    }

    /// One space by id, to edit.
    pub fn space_mut(&mut self, id: &str) -> Option<&mut SpaceData> {
        self.spaces.iter_mut().find(|s| s.id == id)
    }

    /// Where `id` sits in the selector, counting from 1 — what its shortcut is.
    pub fn space_position(&self, id: &str) -> Option<usize> {
        self.spaces.iter().position(|s| s.id == id).map(|i| i + 1)
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            spaces: vec![SpaceData::default_space(
                Some(default_task_provider()),
                LibraryConfig::default(),
            )],
            active_space: default_active_space(),
            custom_theme_id: None,
            theme_mode: ThemeMode::default(),
            active_session: None,
            sidebar: SidebarSettings::default(),
            harness_files: HarnessFilesSettings::default(),
            harness: HarnessConfig::default(),
            github_enterprise_hosts: Vec::new(),
            worktree_ports: Default::default(),
            secrets: SecretsSettings::default(),
            test_env: TestEnvSettings::default(),
            wireframes: WireframeSettings::default(),
            gh_path: None,
            automations: Default::default(),
            machines: Default::default(),
            status_board: StatusBoardSettings::default(),
            show_focused_border: default_show_focused_border(),
            whats_new_seen_version: None,
            show_whats_new_after_update: true,
            agent_panel_pins: default_agent_panel_pins(),
            color_tinted_background: false,
            font_size: default_font_size(),
            font_family: default_font_family(),
            line_height: default_line_height(),
            ui_font_size: default_ui_font_size(),
            ui_font_family: default_ui_font_family(),
            file_font_size: default_file_font_size(),
            file_font_family: default_file_font_family(),
            file_line_height: default_file_line_height(),
            cursor_style: CursorShape::default(),
            cursor_blink: default_cursor_blink(),
            scrollback_lines: default_scrollback_lines(),
            terminal_close_grace_secs: default_terminal_close_grace_secs(),
            default_shell: ShellType::default(),
            show_start_page: false,
            start_page_buttons: Vec::new(),
            show_shell_selector: false,
            auto_hide_single_terminal_header: false,
            show_terminal_name_when_inactive: false,
            show_active_terminal_title: false,
            session_backend: SessionBackend::default(),
            pane_memory: PaneMemoryLimits::default(),
            auto_resume_agent_sessions: false,
            expand_terminal_list_on_open: false,
            claude_remote: false,
            claude_remote_channel: true,
            ai_proxy_enabled: false,
            file_opener: default_file_opener(),
            close_file_viewer_on_open_externally: false,
            hooks: HooksConfig::default(),
            diff_view_mode: DiffViewMode::default(),
            remote_server_enabled: false,
            remote_listen_address: default_remote_listen_address(),
            // Secure-by-default for FRESH installs (AppSettings::default()).
            // Existing settings.json files predate this key; serde's per-field
            // `#[serde(default)]` fills them with `false`, so already-configured
            // users keep their plain-http behavior until they opt in / upgrade.
            remote_tls_enabled: true,
            min_column_width: default_min_column_width(),
            min_tile_width: default_min_tile_width(),
            min_tile_height: default_min_tile_height(),
            diff_ignore_whitespace: false,
            diff_wrap_lines: false,
            blame_visible: false,
            detached_overlays_by_default: false,
            cap_unfocused_window_fps: false,
            hide_projects_without_terminals: false,
            detached_overlay_bounds: None,
            auto_update_enabled: default_auto_update_enabled(),
            enabled_extensions: HashSet::new(),
            extension_settings: HashMap::new(),
            claude_code_integration: false,
            codex_integration: false,
            idle_timeout_secs: default_idle_timeout_secs(),
            worktree: WorktreeConfig::default(),
            remote_connections: Vec::new(),
            terminal_ctrl_c_copies_selection: false,
            terminal_right_click_opens_menu: true,
            terminal_drag_selects_in_mouse_mode: false,
            terminal_double_click_selects_in_mouse_mode: false,
            terminal_option_as_meta: false,
            file_finder: FileFinderSettings::default(),
            header_density: HeaderDensity::default(),
            status_bar: StatusBarSettings::default(),
            notifications: NotificationSettings::default(),
            allow_clipboard_read: false,
        }
    }
}

fn default_active_space() -> String {
    okena_core::spaces::DEFAULT_SPACE_ID.to_string()
}

fn default_settings_version() -> u32 {
    // Return 0 for settings files without version field (pre-versioning)
    0
}

/// How many agent panel actions can be pinned beside its ⋯ menu.
pub const MAX_AGENT_PANEL_PINS: usize = 3;

/// The studio button the panel always had.
fn default_agent_panel_pins() -> Vec<String> {
    vec!["studio".to_string()]
}

fn default_show_focused_border() -> bool {
    false
}

fn default_auto_update_enabled() -> bool {
    true
}

fn default_font_size() -> f32 {
    14.0
}

fn default_font_family() -> String {
    "JetBrains Mono".to_string()
}

fn default_line_height() -> f32 {
    1.3
}

fn default_ui_font_size() -> f32 {
    13.0
}

fn default_ui_font_family() -> String {
    ".SystemUIFont".to_string()
}

fn default_file_font_size() -> f32 {
    12.0
}

fn default_file_line_height() -> f32 {
    1.8
}

fn default_file_font_family() -> String {
    default_font_family()
}

fn default_cursor_blink() -> bool {
    false
}

fn default_scrollback_lines() -> u32 {
    10000
}

/// Bounds the value wherever settings enter: the settings file, a settings
/// patch from a client or the CLI, and the daemon's snapshot on a client.
fn deserialize_scrollback_lines<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<u32, D::Error> {
    Ok(u32::deserialize(deserializer)?.clamp(MIN_SCROLLBACK_LINES, MAX_SCROLLBACK_LINES))
}

fn default_terminal_close_grace_secs() -> u32 {
    5
}

pub const MIN_FONT_SIZE: f32 = 8.0;
pub const MAX_FONT_SIZE: f32 = 48.0;
/// Bounds of the UI and the file viewer font sizes.
pub const MIN_UI_FONT_SIZE: f32 = 8.0;
pub const MAX_UI_FONT_SIZE: f32 = 24.0;
/// Bounds of the terminal and the file viewer line heights.
pub const MIN_LINE_HEIGHT: f32 = 1.0;
pub const MAX_LINE_HEIGHT: f32 = 3.0;
pub const MAX_TERMINAL_CLOSE_GRACE_SECS: u32 = 60;

// Like `deserialize_scrollback_lines`, these bound the value on every parse,
// so the settings file, a client patch and a daemon snapshot share one range.
fn deserialize_font_size<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<f32, D::Error> {
    Ok(f32::deserialize(deserializer)?.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE))
}

fn deserialize_ui_font_size<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<f32, D::Error> {
    Ok(f32::deserialize(deserializer)?.clamp(MIN_UI_FONT_SIZE, MAX_UI_FONT_SIZE))
}

fn deserialize_line_height<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<f32, D::Error> {
    Ok(f32::deserialize(deserializer)?.clamp(MIN_LINE_HEIGHT, MAX_LINE_HEIGHT))
}

/// 0 disables the grace window; anything else is capped at a minute.
fn deserialize_terminal_close_grace_secs<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<u32, D::Error> {
    Ok(u32::deserialize(deserializer)?.min(MAX_TERMINAL_CLOSE_GRACE_SECS))
}

fn default_file_opener() -> String {
    String::new()
}

fn default_min_column_width() -> f32 {
    400.0
}

fn default_min_tile_width() -> f32 {
    600.0
}

fn default_min_tile_height() -> f32 {
    300.0
}

fn default_idle_timeout_secs() -> u32 {
    0
}

fn default_remote_listen_address() -> String {
    "127.0.0.1".to_string()
}

/// Get the settings file path
pub fn get_settings_path() -> std::path::PathBuf {
    super::persistence::get_config_dir().join("settings.json")
}

/// Load app settings from disk with robust error handling and migration support
pub fn load_settings() -> AppSettings {
    let path = get_settings_path();
    log::info!("[settings] loading from {}", path.display());

    if !path.exists() {
        log::warn!(
            "[settings] file not found at {}, using defaults",
            path.display()
        );
        return AppSettings::default();
    }

    let content = match std::fs::read_to_string(&path) {
        Ok(content) => content,
        Err(e) => {
            log::error!("Failed to read settings file {}: {}", path.display(), e);
            return AppSettings::default();
        }
    };

    // First, try direct deserialization (fast path for valid settings)
    match serde_json::from_str::<AppSettings>(&content) {
        Ok(mut settings) => {
            let old_version = settings.version;
            settings = migrate_settings(settings);
            if settings.version != old_version {
                log::info!(
                    "Settings migrated from v{} to v{}",
                    old_version,
                    settings.version
                );
                if let Err(e) = save_settings(&settings) {
                    log::warn!("Failed to save migrated settings: {}", e);
                }
            }
            return settings;
        }
        Err(e) => {
            log::warn!(
                "Failed to parse settings directly: {}, attempting partial recovery",
                e
            );
        }
    }

    // Fallback: partial recovery using serde_json::Value
    match recover_settings_from_json(&content) {
        Ok(mut settings) => {
            log::info!("Successfully recovered settings with partial data");
            settings = migrate_settings(settings);
            // Save the recovered settings to fix the file
            if let Err(e) = save_settings(&settings) {
                log::warn!("Failed to save recovered settings: {}", e);
            }
            settings
        }
        Err(e) => {
            log::error!("Failed to recover settings from {}: {}", path.display(), e);
            log::error!("Using default settings. Your old settings file has been preserved.");
            AppSettings::default()
        }
    }
}

/// Attempt to recover settings from a potentially malformed JSON file.
///
/// Every `AppSettings` field carries `#[serde(default)]`, so the only thing
/// that makes a settings file fail to deserialize directly is a single field
/// holding a value of the wrong type. Rather than enumerate fields by hand
/// (which silently drops every field not listed, and breaks whenever a new
/// setting is added without updating this function), we recover *generically*:
/// we drop only the offending key(s) from the JSON object and let
/// `#[serde(default)]` fill the gaps. Every field that parses — including
/// fields added after this function was written — is preserved.
fn recover_settings_from_json(content: &str) -> Result<AppSettings> {
    use anyhow::Context;
    use serde_json::{Map, Value};

    let settings = if let Ok(settings) = serde_json::from_str::<AppSettings>(content) {
        // Fast path: the file is valid as-is. (`load_settings` already tries
        // this, but recovering directly keeps the function correct in isolation
        // and cheap in the common case.)
        settings
    } else {
        let value: Value =
            serde_json::from_str(content).context("Settings file is not valid JSON")?;

        let obj = value
            .as_object()
            .context("Settings file root is not a JSON object")?;

        // Rebuild the object key-by-key, keeping a key only if the accumulated
        // object still deserializes into `AppSettings`. Because no field uses
        // `#[serde(flatten)]`, aliases, or `deny_unknown_fields`, top-level keys
        // are independent: a key that parses on its own keeps parsing alongside
        // the others, and a key with a wrong-typed value is the only one dropped.
        let mut cleaned = Map::new();
        for (key, val) in obj {
            let mut candidate = cleaned.clone();
            candidate.insert(key.clone(), val.clone());
            if serde_json::from_value::<AppSettings>(Value::Object(candidate.clone())).is_ok() {
                cleaned = candidate;
            } else {
                log::warn!("Could not parse setting '{key}', falling back to its default");
            }
        }

        serde_json::from_value::<AppSettings>(Value::Object(cleaned))
            .context("Failed to deserialize recovered settings")?
    };

    Ok(settings)
}

/// Migrate settings from older versions to the current version
fn migrate_settings(mut settings: AppSettings) -> AppSettings {
    let original_version = settings.version;

    // Migration from version 0 (pre-versioning) to version 1
    if settings.version == 0 {
        log::info!("Migrating settings from pre-versioning (v0) to v1");
        // No structural changes needed for v0 -> v1, just mark as migrated
        settings.version = 1;
    }

    // v1 -> v2: flat HooksConfig → grouped (project/terminal/worktree).
    // The custom Deserialize impl on HooksConfig handles the actual conversion;
    // this just bumps the version so the grouped format is written on next save.
    if settings.version == 1 {
        log::info!("Migrating settings from v1 to v2 (grouped hooks)");
        settings.version = 2;
    }

    // v2 -> v3: migrate per-extension bool flags to enabled_extensions set.
    if settings.version == 2 {
        log::info!("Migrating settings from v2 to v3 (extension system)");
        if settings.claude_code_integration {
            settings
                .enabled_extensions
                .insert("claude-code".to_string());
        }
        if settings.codex_integration {
            settings.enabled_extensions.insert("codex".to_string());
        }
        if settings.auto_update_enabled {
            settings.enabled_extensions.insert("updater".to_string());
        }
        settings.claude_code_integration = false;
        settings.codex_integration = false;
        settings.auto_update_enabled = false;
        settings.version = 3;
    }

    // v3 -> v4: the Claude Code, Codex and GitHub extensions became Usage
    // (agents' limits) and Status (services' health), each choosing what it
    // shows. Whatever was on keeps showing.
    if settings.version == 3 {
        log::info!("Migrating settings from v3 to v4 (usage and status extensions)");
        fold_into_usage_and_status(&mut settings);
        settings.version = 4;
    }

    // v4 -> v5: spaces. The one task backend and the one set of Specs and
    // Knowledge roots become the Default space's. Nothing moves and nothing is
    // lost — `ensure_spaces` does the fold, and it runs unconditionally below
    // because a file that already has a `spaces` list still needs its
    // invariants (Default present and first, `active_space` real) checked.
    if settings.version == 4 {
        log::info!("Migrating settings from v4 to v5 (spaces)");
        settings.version = 5;
    }

    // v5 -> v6: the Library (QBL-440). Each space's `specs` and `knowledge`
    // become its `library.spec` and `library.knowledge`. The fold happened
    // where the space was read (`okena_core::spaces::SpaceData`), so the
    // values are already in place; this bumps the version so the file is
    // written back at once and the two old keys stop being a second source
    // of truth.
    if settings.version == 5 {
        log::info!("Migrating settings from v5 to v6 (library)");
        settings.version = 6;
    }
    settings.ensure_spaces();

    // Ensure version is current
    if settings.version < SETTINGS_VERSION {
        log::warn!(
            "Settings version {} is older than current version {}, some settings may use defaults",
            original_version,
            SETTINGS_VERSION
        );
        settings.version = SETTINGS_VERSION;
    }

    settings
}

/// Turn the old per-product extensions on in `enabled_extensions` into Usage
/// and Status with the same products chosen. Claude's `config_dir` stays under
/// `"claude-code"`, where the daemon reads it.
fn fold_into_usage_and_status(settings: &mut AppSettings) {
    let was_on = |id: &str| settings.enabled_extensions.contains(id);
    let claude = was_on("claude-code");
    let codex = was_on("codex");
    let github = was_on("github");
    let pick = |pairs: &[(bool, &str)]| -> Vec<String> {
        pairs
            .iter()
            .filter(|(on, _)| *on)
            .map(|(_, slug)| slug.to_string())
            .collect()
    };
    let agents = pick(&[(claude, "claude"), (codex, "codex")]);
    let services = pick(&[(claude, "claude"), (codex, "codex"), (github, "github")]);
    for (id, key, chosen) in [("usage", "agents", agents), ("status", "services", services)] {
        if chosen.is_empty() {
            continue;
        }
        settings.enabled_extensions.insert(id.to_string());
        let blob = settings
            .extension_settings
            .entry(id.to_string())
            .or_insert_with(|| serde_json::json!({}));
        if blob.is_object() && blob.get(key).is_none() {
            blob[key] = serde_json::json!(chosen);
        }
    }
    for old in ["claude-code", "codex", "github"] {
        settings.enabled_extensions.remove(old);
    }
}

/// Process-level mutex for settings file access.
static SETTINGS_LOCK: Mutex<()> = Mutex::new(());

/// Save app settings to disk.
///
/// `remote_connections` are managed separately via `update_remote_connections()`,
/// so this function preserves whatever is on disk rather than overwriting with
/// the (potentially stale) in-memory copy.
pub fn save_settings(settings: &AppSettings) -> Result<()> {
    let _slow = okena_core::timing::SlowGuard::new("save_settings");
    let _guard = SETTINGS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _file_guard = acquire_settings_file_lock()?;
    save_settings_locked(settings)
}

fn acquire_settings_file_lock() -> Result<std::fs::File> {
    let lock_path = get_settings_path().with_extension("lock");
    if let Some(parent) = lock_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    FileExt::lock_exclusive(&file)?;
    Ok(file)
}

/// Inner save — caller holds both process and file locks.
fn save_settings_locked(settings: &AppSettings) -> Result<()> {
    let path = get_settings_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    // Preserve remote_connections from disk (they are managed out-of-band
    // by update_remote_connections and not kept in SettingsState's in-memory copy).
    let mut to_save = settings.clone();
    if let Ok(content) = std::fs::read_to_string(&path)
        && let Ok(on_disk) = serde_json::from_str::<AppSettings>(&content)
    {
        to_save.remote_connections = on_disk.remote_connections;
    }

    write_settings_locked(&to_save)
}

/// Write a complete settings value. Caller holds both settings locks.
fn write_settings_locked(settings: &AppSettings) -> Result<()> {
    write_settings_file(&get_settings_path(), settings)
}

fn write_settings_file(path: &std::path::Path, settings: &AppSettings) -> Result<()> {
    let content = serde_json::to_string_pretty(settings)?;

    // Atomic write: tmp + fsync + rename ensures the file is never partial.
    let tmp_path = path.with_extension("json.tmp");
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp_path)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp_path, path)?;
    Ok(())
}

/// Atomically load, update, and save the `remote_connections` field in settings.
///
/// Uses the same process and cross-process locks as [`save_settings`].
pub fn update_remote_connections<F>(updater: F) -> Result<()>
where
    F: FnOnce(&mut Vec<RemoteConnectionConfig>),
{
    let _slow = okena_core::timing::SlowGuard::new("update_remote_connections");
    let _guard = SETTINGS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _file_guard = acquire_settings_file_lock()?;

    let result = update_remote_connections_at(&get_settings_path(), updater);
    if let Err(error) = &result {
        log::error!("[settings] remote connections not saved: {error:#}");
    }
    result
}

/// The whole file is rewritten, so it is read like `load_settings` does: a
/// wrong-typed key falls back to its default and every other key is kept.
/// A file that cannot be read or is not JSON is never overwritten.
fn update_remote_connections_at<F>(path: &std::path::Path, updater: F) -> Result<()>
where
    F: FnOnce(&mut Vec<RemoteConnectionConfig>),
{
    use anyhow::Context;

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut settings = match std::fs::read_to_string(path) {
        Ok(content) => settings_for_update(&content)
            .with_context(|| format!("refusing to overwrite {}", path.display()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => AppSettings::default(),
        Err(error) => {
            return Err(error).with_context(|| format!("could not read {}", path.display()));
        }
    };
    updater(&mut settings.remote_connections);
    write_settings_file(path, &settings)
}

fn settings_for_update(content: &str) -> Result<AppSettings> {
    let settings = migrate_settings(recover_settings_from_json(content)?);
    // Recovery drops a key it cannot parse; for this key the rewrite would erase every
    // saved connection with its token and pinned certificate.
    let raw: serde_json::Value = serde_json::from_str(content)?;
    if let Some(connections) = raw.get("remote_connections")
        && Vec::<RemoteConnectionConfig>::deserialize(connections).is_err()
    {
        anyhow::bail!("remote_connections does not parse");
    }
    Ok(settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hooks_config_grouped_round_trip() {
        let config = HooksConfig {
            project: ProjectHooks {
                on_open: Some("echo open".into()),
                on_close: Some("echo close".into()),
            },
            terminal: TerminalHooks {
                on_create: Some("echo create".into()),
                on_close: Some("echo exit".into()),
                shell_wrapper: Some("devcontainer exec -- {shell}".into()),
            },
            worktree: WorktreeHooks {
                on_create: Some("npm install".into()),
                on_close: Some("cleanup".into()),
                pre_merge: Some("lint".into()),
                post_merge: Some("notify".into()),
                before_remove: Some("backup".into()),
                after_remove: Some("log".into()),
                on_rebase_conflict: Some("terminal: claude -p \"fix\"".into()),
                on_dirty_close: Some("echo dirty".into()),
            },
        };
        let json = serde_json::to_string(&config).unwrap();
        let deserialized: HooksConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.project.on_open, Some("echo open".into()));
        assert_eq!(
            deserialized.terminal.shell_wrapper,
            Some("devcontainer exec -- {shell}".into())
        );
        assert_eq!(deserialized.worktree.pre_merge, Some("lint".into()));
        assert_eq!(deserialized.worktree.after_remove, Some("log".into()));
    }

    #[test]
    fn hooks_config_old_flat_format_migrates() {
        let json = r#"{
            "on_project_open": "echo open",
            "on_project_close": "echo close",
            "pre_merge": "lint",
            "worktree_removed": "log",
            "before_worktree_remove": "backup"
        }"#;
        let config: HooksConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.project.on_open, Some("echo open".into()));
        assert_eq!(config.project.on_close, Some("echo close".into()));
        assert_eq!(config.worktree.pre_merge, Some("lint".into()));
        assert_eq!(config.worktree.after_remove, Some("log".into()));
        assert_eq!(config.worktree.before_remove, Some("backup".into()));
        // Terminal hooks not present in old format
        assert!(config.terminal.on_create.is_none());
        assert!(config.terminal.shell_wrapper.is_none());
    }

    #[test]
    fn hooks_config_old_flat_partial() {
        let json = r#"{"on_project_open": "echo open"}"#;
        let config: HooksConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.project.on_open, Some("echo open".into()));
        assert!(config.worktree.pre_merge.is_none());
        assert!(config.worktree.after_remove.is_none());
    }

    #[test]
    fn status_board_column_edits_keep_ids_and_report_changes() {
        use okena_core::theme::FolderColor;
        let mut board = StatusBoardSettings::default();
        let ids =
            |b: &StatusBoardSettings| b.columns.iter().map(|c| c.id.clone()).collect::<Vec<_>>();

        assert!(board.rename_column("review", "QA".into()));
        assert!(!board.rename_column("review", "QA".into()), "same name");
        assert!(!board.rename_column("missing", "X".into()));
        assert_eq!(board.column("review").unwrap().name, "QA");

        assert!(board.set_column_color("done", FolderColor::Green));
        assert!(!board.set_column_color("done", FolderColor::Green));
        assert_eq!(board.column("done").unwrap().color, FolderColor::Green);

        assert!(board.move_column("done", 0));
        assert_eq!(ids(&board), ["done", "todo", "in-progress", "review"]);
        assert!(board.move_column("done", 3));
        assert_eq!(ids(&board), ["todo", "in-progress", "review", "done"]);
        assert!(!board.move_column("done", 3), "already there");
        assert!(!board.move_column("done", 4), "past the end");
        assert!(!board.move_column("missing", 0));

        assert!(board.remove_column("in-progress"));
        assert!(!board.remove_column("in-progress"));
        assert_eq!(ids(&board), ["todo", "review", "done"]);
    }

    #[test]
    fn status_board_defaults_when_absent_and_keeps_custom_columns() {
        // A settings.json from before the board existed gets the default
        // columns; one that names its own keeps them verbatim, ids included.
        let settings: AppSettings = serde_json::from_str("{}").unwrap();
        assert!(!settings.status_board.enabled, "the board is opt-in");
        let ids: Vec<&str> = settings
            .status_board
            .columns
            .iter()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(ids, vec!["todo", "in-progress", "review", "done"]);
        assert_eq!(
            settings
                .status_board
                .column("review")
                .map(|c| c.name.as_str()),
            Some("Review")
        );
        assert!(settings.status_board.column("missing").is_none());

        let json = r#"{"status_board":{"columns":[{"id":"qa","name":"QA"}]}}"#;
        let settings: AppSettings = serde_json::from_str(json).unwrap();
        assert_eq!(
            settings.status_board.columns,
            vec![BoardColumn::new("qa", "QA")]
        );
    }

    #[test]
    fn status_board_no_status_color_defaults_grey_and_round_trips() {
        use okena_core::theme::FolderColor;
        let settings: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.status_board.no_status_color, FolderColor::Default);
        // Grey is the default, so it stays out of settings.json.
        let json = serde_json::to_value(&settings.status_board).unwrap();
        assert!(json.get("no_status_color").is_none());

        let mut board = settings.status_board;
        board.no_status_color = FolderColor::Blue;
        let json = serde_json::to_string(&board).unwrap();
        let back: StatusBoardSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.no_status_color, FolderColor::Blue);
    }

    #[test]
    fn status_board_no_status_position_defaults_last_and_round_trips() {
        let settings: AppSettings = serde_json::from_str("{}").unwrap();
        let mut board = settings.status_board;
        assert_eq!(board.no_status_index(), board.columns.len());
        // Last is the default, so it stays out of settings.json.
        let json = serde_json::to_value(&board).unwrap();
        assert!(json.get("no_status_position").is_none());

        assert!(board.set_no_status_index(1));
        let json = serde_json::to_string(&board).unwrap();
        let back: StatusBoardSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.no_status_index(), 1);

        // A stale position past the end reads as last.
        board.no_status_position = Some(99);
        assert_eq!(board.no_status_index(), board.columns.len());
    }

    fn board_order(board: &StatusBoardSettings) -> Vec<String> {
        let mut order: Vec<String> = board.columns.iter().map(|c| c.id.clone()).collect();
        order.insert(board.no_status_index(), "-".to_string());
        order
    }

    fn abc() -> StatusBoardSettings {
        StatusBoardSettings {
            columns: vec![
                BoardColumn::new("a", "A"),
                BoardColumn::new("b", "B"),
                BoardColumn::new("c", "C"),
            ],
            ..StatusBoardSettings::default()
        }
    }

    #[test]
    fn stepping_no_status_moves_it_between_columns() {
        let mut board = abc();
        assert_eq!(board_order(&board), ["a", "b", "c", "-"]);
        assert!(!board.step_in_board_order(None, 1));
        assert!(board.step_in_board_order(None, -1));
        assert_eq!(board_order(&board), ["a", "b", "-", "c"]);
        assert!(board.step_in_board_order(None, -1));
        assert!(board.step_in_board_order(None, -1));
        assert_eq!(board_order(&board), ["-", "a", "b", "c"]);
        assert!(!board.step_in_board_order(None, -1));
        assert!(board.step_in_board_order(None, 3));
        assert_eq!(board_order(&board), ["a", "b", "c", "-"]);
        assert_eq!(board.no_status_position, None);
    }

    #[test]
    fn stepping_a_column_past_no_status_moves_no_status() {
        let mut board = abc();
        board.set_no_status_index(1);
        assert_eq!(board_order(&board), ["a", "-", "b", "c"]);
        assert!(board.step_in_board_order(Some("b"), -1));
        assert_eq!(board_order(&board), ["a", "b", "-", "c"]);
        assert!(board.step_in_board_order(Some("b"), 1));
        assert_eq!(board_order(&board), ["a", "-", "b", "c"]);
        assert!(board.step_in_board_order(Some("c"), -1));
        assert_eq!(board_order(&board), ["a", "-", "c", "b"]);
        assert!(board.step_in_board_order(Some("a"), 1));
        assert_eq!(board_order(&board), ["-", "a", "c", "b"]);
        assert!(!board.step_in_board_order(Some("b"), 1));
        assert!(board.step_in_board_order(Some("a"), -1));
        assert_eq!(board_order(&board), ["a", "-", "c", "b"]);
        assert!(!board.step_in_board_order(Some("gone"), 1));
    }

    #[test]
    fn removing_a_column_keeps_no_status_between_its_neighbours() {
        let mut board = abc();
        board.set_no_status_index(2);
        assert!(board.remove_column("a"));
        assert_eq!(board_order(&board), ["b", "-", "c"]);
        assert!(board.remove_column("c"));
        assert_eq!(board_order(&board), ["b", "-"]);
        assert_eq!(board.no_status_position, None);
        // Added columns land before a last "No status".
        board.add_column("D");
        assert_eq!(board.no_status_index(), 2);
    }

    #[test]
    fn status_board_column_added_after_a_removal_gets_a_fresh_id() {
        let mut board = StatusBoardSettings::default();
        let removed = board.add_column("New column");
        board.columns.retain(|c| c.id != removed);

        let added = board.add_column("New column");
        assert_ne!(
            added, removed,
            "a new column must not adopt a removed one's statuses"
        );
        let ids: Vec<&str> = board.columns.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["todo", "in-progress", "review", "done", added.as_str()]
        );
    }

    #[test]
    fn hooks_config_empty_json_deserializes_to_defaults() {
        let json = "{}";
        let config: HooksConfig = serde_json::from_str(json).unwrap();
        assert!(config.project.on_open.is_none());
        assert!(config.terminal.on_create.is_none());
        assert!(config.worktree.pre_merge.is_none());
    }

    #[test]
    fn hooks_config_grouped_serializes_cleanly() {
        // Empty config should serialize to just {}
        let config = HooksConfig::default();
        let json = serde_json::to_string(&config).unwrap();
        assert_eq!(json, "{}");
    }

    #[test]
    fn worktree_auto_track_is_opt_in() {
        assert!(!WorktreeConfig::default().auto_track);
        let config: WorktreeConfig = serde_json::from_str("{}").unwrap();
        assert!(!config.auto_track);
        assert_eq!(config.auto_track_ignore, default_auto_track_ignore());
    }

    #[test]
    fn remote_tls_on_by_default_including_existing_configs() {
        // Fresh install (no settings.json) uses AppSettings::default() → TLS on.
        assert!(
            AppSettings::default().remote_tls_enabled,
            "fresh installs should default to TLS on"
        );
        // Existing settings.json predates the key and defaults to ON too. TLS
        // only takes effect when a non-loopback listener is configured.
        let existing: AppSettings = serde_json::from_str(r#"{"version": 2}"#).unwrap();
        assert!(
            existing.remote_tls_enabled,
            "existing configs without the key default to TLS on"
        );
        // An explicit opt-out is still respected.
        let explicit: AppSettings =
            serde_json::from_str(r#"{"version": 2, "remote_tls_enabled": false}"#).unwrap();
        assert!(!explicit.remote_tls_enabled);
    }

    #[test]
    fn migrate_v2_claude_code_integration_to_enabled_extensions() {
        let json = r#"{"version": 2, "claude_code_integration": true}"#;
        let settings: AppSettings = serde_json::from_str(json).unwrap();
        let migrated = migrate_settings(settings);
        assert_eq!(migrated.version, SETTINGS_VERSION);
        // Through v3's "claude-code" to v4's Usage and Status.
        assert!(migrated.enabled_extensions.contains("usage"));
        assert_eq!(migrated.extension_settings["usage"]["agents"], serde_json::json!(["claude"]));
        assert!(!migrated.enabled_extensions.contains("claude-code"));
    }

    #[test]
    fn migrate_v2_codex_integration_to_enabled_extensions() {
        let json = r#"{"version": 2, "codex_integration": true}"#;
        let settings: AppSettings = serde_json::from_str(json).unwrap();
        let migrated = migrate_settings(settings);
        assert_eq!(migrated.extension_settings["usage"]["agents"], serde_json::json!(["codex"]));
    }

    #[test]
    fn migrate_v2_both_integrations() {
        let json = r#"{"version": 2, "claude_code_integration": true, "codex_integration": true}"#;
        let settings: AppSettings = serde_json::from_str(json).unwrap();
        let migrated = migrate_settings(settings);
        assert_eq!(
            migrated.extension_settings["usage"]["agents"],
            serde_json::json!(["claude", "codex"])
        );
    }

    #[test]
    fn migrate_v2_no_integrations_only_updater() {
        // auto_update_enabled defaults to true, so updater is migrated
        let json = r#"{"version": 2}"#;
        let settings: AppSettings = serde_json::from_str(json).unwrap();
        let migrated = migrate_settings(settings);
        assert_eq!(migrated.enabled_extensions.len(), 1);
        assert!(migrated.enabled_extensions.contains("updater"));
        assert!(!migrated.enabled_extensions.contains("claude-code"));
    }

    #[test]
    fn migrate_v3_folds_claude_codex_and_github_into_usage_and_status() {
        let json = r#"{
            "version": 3,
            "enabled_extensions": ["claude-code", "github", "updater"],
            "extension_settings": { "claude-code": { "config_dir": "~/.claude-work" } }
        }"#;
        let settings: AppSettings = serde_json::from_str(json).unwrap();
        let migrated = migrate_settings(settings);
        assert_eq!(migrated.version, SETTINGS_VERSION);
        let on = &migrated.enabled_extensions;
        assert!(on.contains("usage") && on.contains("status") && on.contains("updater"));
        assert!(!on.contains("claude-code") && !on.contains("github"));
        let ext = &migrated.extension_settings;
        assert_eq!(ext["usage"]["agents"], serde_json::json!(["claude"]));
        assert_eq!(ext["status"]["services"], serde_json::json!(["claude", "github"]));
        // Claude's login dir stays where the daemon reads it.
        assert_eq!(ext["claude-code"]["config_dir"], "~/.claude-work");
    }

    #[test]
    fn migrate_v3_with_github_alone_turns_on_status_only() {
        let json = r#"{"version": 3, "enabled_extensions": ["github"]}"#;
        let settings: AppSettings = serde_json::from_str(json).unwrap();
        let migrated = migrate_settings(settings);
        assert!(migrated.enabled_extensions.contains("status"));
        assert!(!migrated.enabled_extensions.contains("usage"));
        assert!(!migrated.extension_settings.contains_key("usage"));
    }

    #[test]
    fn migrate_v2_auto_update_disabled() {
        let json = r#"{"version": 2, "auto_update_enabled": false}"#;
        let settings: AppSettings = serde_json::from_str(json).unwrap();
        let migrated = migrate_settings(settings);
        assert!(!migrated.enabled_extensions.contains("updater"));
    }

    #[test]
    fn the_knowledge_root_order_survives_a_restart_and_stays_absent_until_set() {
        // What "the order is saved with the user's settings and survives a
        // restart" comes down to: the list round-trips through the file, and a
        // user who never arranged anything gets no key written at all.
        // The order belongs to a space now (QBL-430), so it round-trips there.
        let mut arranged = AppSettings::default();
        arranged.active_space_mut().library.knowledge.order =
            vec!["path:/repo/.okena/knowledge".into(), "store:acme-eng".into()];
        let written = serde_json::to_string(&arranged).expect("serialize");
        let read_back: AppSettings = serde_json::from_str(&written).expect("deserialize");
        assert_eq!(
            read_back.active_space().library.knowledge.order,
            ["path:/repo/.okena/knowledge", "store:acme-eng"],
            "the order a restart reads back is the order that was saved"
        );

        let untouched = serde_json::to_string(&AppSettings::default()).expect("serialize");
        assert!(
            !untouched.contains("\"order\""),
            "an order nobody has set should not be written: {untouched}"
        );
        // And a file written before this story still loads, with no order —
        // folded into the Default space along with the rest of the block.
        let mut old: AppSettings =
            serde_json::from_str(r#"{"harness":{"knowledge":{"clone_dir":"~/k"}}}"#)
                .expect("an older file still loads");
        old.ensure_spaces();
        assert!(old.active_space().library.knowledge.order.is_empty());
        assert_eq!(old.active_space().library.knowledge.clone_dir.as_deref(), Some("~/k"));
    }

    #[test]
    fn a_settings_file_still_naming_a_prompts_store_loads_and_drops_it() {
        // QBL-415 removed `harness.knowledge.prompts`: briefs resolve across
        // every root now, so there is nothing to point at. A settings file
        // written before that must still load — with the rest of the knowledge
        // block intact — and must not carry the dead key forward on a save.
        let json = r#"{
            "harness": {
                "knowledge": {
                    "projects": false,
                    "clone_dir": "~/k",
                    "prompts": "store:acme-eng"
                }
            }
        }"#;
        let mut loaded: AppSettings = serde_json::from_str(json).expect("an old file still loads");
        // The block is read into the Default space now (QBL-430), which is
        // where knowledge settings live.
        loaded.ensure_spaces();
        let knowledge = &loaded.active_space().library.knowledge;
        assert!(!knowledge.projects);
        assert_eq!(knowledge.clone_dir.as_deref(), Some("~/k"));

        let saved = serde_json::to_string(&loaded).expect("serialize");
        assert!(!saved.contains("prompts"), "the dead key survived a save");
    }

    // ---- spaces (QBL-430) ----

    #[test]
    fn a_settings_file_from_before_spaces_becomes_one_default_space() {
        // The acceptance case: after the update everything is in Default and
        // looks exactly as it did.
        let json = r#"{
            "version": 4,
            "harness": {
                "task_provider": "azure_devops",
                "specs": { "registry": false, "projects": true, "folders": ["~/specs"] },
                "knowledge": { "projects": false, "clone_dir": "~/k" }
            }
        }"#;
        let loaded: AppSettings = serde_json::from_str(json).expect("loads");
        let migrated = migrate_settings(loaded);

        assert_eq!(migrated.spaces.len(), 1);
        let d = migrated.active_space();
        assert!(d.is_default());
        assert_eq!(d.name, "Default");
        assert_eq!(d.connection.as_deref(), Some("azure_devops"));
        assert_eq!(d.library.spec.folders, ["~/specs"]);
        assert!(!d.library.spec.registry);
        assert!(!d.library.knowledge.projects);
        assert_eq!(d.library.knowledge.clone_dir.as_deref(), Some("~/k"));
        assert!(d.tasks.is_empty(), "Default keeps no filters");
        assert_eq!(migrated.active_space, "default");
    }

    #[test]
    fn the_legacy_spec_repo_is_folded_into_the_default_spaces_folders() {
        let json = r#"{
            "version": 4,
            "harness": { "spec_repo": "~/legacy", "specs": { "folders": ["~/specs"] } }
        }"#;
        let migrated = migrate_settings(serde_json::from_str(json).expect("loads"));
        assert_eq!(migrated.active_space().library.spec.folders, ["~/legacy", "~/specs"]);
    }

    #[test]
    fn the_legacy_keys_are_gone_after_a_save() {
        // Two sources of truth for the same setting is the failure mode this
        // guards: once the fold has happened the harness block must not still
        // carry a task backend and a root list.
        let json = r#"{
            "version": 4,
            "harness": { "task_provider": "linear", "spec_repo": "~/legacy",
                         "specs": { "folders": ["~/s"] }, "knowledge": { "projects": false } }
        }"#;
        let migrated = migrate_settings(serde_json::from_str(json).expect("loads"));
        let saved = serde_json::to_string(&migrated).expect("serialize");
        assert!(!saved.contains("task_provider"), "got {saved}");
        assert!(!saved.contains("spec_repo"), "got {saved}");
        assert!(saved.contains("\"spaces\""), "got {saved}");
        // And it round-trips without gaining a space.
        let back: AppSettings = serde_json::from_str(&saved).expect("reload");
        assert_eq!(back.spaces.len(), 1);
        assert_eq!(back.active_space().library.spec.folders, ["~/legacy", "~/s"]);
    }

    #[test]
    fn a_settings_file_with_spaces_from_before_the_library_keeps_every_root() {
        // QBL-440's acceptance case: a profile saved with spaces, each
        // holding `specs` and `knowledge`, opens with the same roots, the same
        // order and the same switches under `library` — in every space, not
        // only the active one.
        let json = r#"{
            "version": 5,
            "active_space": "client-a",
            "spaces": [
                { "id": "default", "name": "Default", "connection": "linear",
                  "specs": { "registry": true, "projects": true, "folders": ["~/specs"] },
                  "knowledge": { "projects": true,
                                 "order": ["store:acme-eng", "path:/repo/.okena/knowledge"] } },
                { "id": "client-a", "name": "Client A",
                  "specs": { "registry": false, "projects": true,
                             "folders": ["~/client-a/specs"], "config_dir": "~/.cfg/openspec" },
                  "knowledge": { "projects": false, "stores": ["client-eng"],
                                 "order": ["store:client-eng"], "clone_dir": "~/client-a/k" } }
            ]
        }"#;
        let migrated = migrate_settings(serde_json::from_str(json).expect("loads"));
        assert_eq!(migrated.spaces.len(), 2);
        assert_eq!(migrated.active_space, "client-a");

        let default = migrated.space("default").expect("default");
        assert_eq!(default.library.spec.folders, ["~/specs"]);
        assert!(default.library.spec.registry);
        assert_eq!(
            default.library.knowledge.order,
            ["store:acme-eng", "path:/repo/.okena/knowledge"]
        );
        assert!(default.library.knowledge.stores.is_none(), "Default still follows every store");

        let client = migrated.active_space();
        assert!(!client.library.spec.registry);
        assert_eq!(client.library.spec.folders, ["~/client-a/specs"]);
        assert_eq!(client.library.spec.config_dir.as_deref(), Some("~/.cfg/openspec"));
        assert!(!client.library.knowledge.projects);
        assert_eq!(
            client.library.knowledge.stores.as_deref(),
            Some(&["client-eng".to_string()][..])
        );
        assert_eq!(client.library.knowledge.order, ["store:client-eng"]);
        assert_eq!(client.library.knowledge.clone_dir.as_deref(), Some("~/client-a/k"));

        // Saved again there is one key per space, and it reads back the same.
        let saved = serde_json::to_value(&migrated).expect("serialize");
        for space in saved["spaces"].as_array().expect("spaces") {
            assert!(space.get("specs").is_none() && space.get("knowledge").is_none(), "{space}");
            assert!(space.get("library").is_some(), "{space}");
        }
        let back: AppSettings = serde_json::from_value(saved).expect("reload");
        assert_eq!(back.spaces, migrated.spaces);
    }

    #[test]
    fn a_profile_with_no_settings_file_still_has_a_default_space() {
        let settings = AppSettings::default();
        assert_eq!(settings.spaces.len(), 1);
        assert!(settings.active_space().is_default());
        assert_eq!(settings.active_space().connection.as_deref(), Some("linear"));
    }

    #[test]
    fn default_is_reinstated_when_a_hand_edited_file_drops_it() {
        let mut settings = AppSettings {
            spaces: vec![SpaceData::new("client-a", "Client A")],
            ..Default::default()
        };
        settings.ensure_spaces();
        assert!(settings.spaces[0].is_default());
        assert_eq!(settings.spaces.len(), 2);
    }

    #[test]
    fn default_is_moved_to_the_front_so_the_first_shortcut_reaches_it() {
        let mut settings = AppSettings::default();
        let default = settings.spaces[0].clone();
        settings.spaces = vec![SpaceData::new("client-a", "Client A"), default];
        settings.ensure_spaces();
        assert_eq!(settings.spaces[0].id, "default");
        assert_eq!(settings.space_position("client-a"), Some(2));
    }

    #[test]
    fn a_duplicate_space_id_is_dropped_rather_than_shadowing_the_first() {
        let mut settings = AppSettings::default();
        let mut second = SpaceData::new("client-a", "Client A");
        second.name = "The second one".into();
        settings.spaces.push(SpaceData::new("client-a", "Client A"));
        settings.spaces.push(second);
        settings.ensure_spaces();
        assert_eq!(settings.spaces.len(), 2);
        assert_eq!(settings.space("client-a").map(|s| s.name.as_str()), Some("Client A"));
    }

    #[test]
    fn an_active_space_that_no_longer_exists_falls_back_to_default() {
        let mut settings = AppSettings {
            active_space: "deleted".into(),
            ..Default::default()
        };
        settings.ensure_spaces();
        assert_eq!(settings.active_space, "default");
        assert!(settings.active_space().is_default());
    }

    #[test]
    fn spaces_survive_a_round_trip_with_their_filters_and_roots() {
        let mut settings = AppSettings::default();
        let mut client = SpaceData::new("client-a", "Client A");
        client.connection = Some("linear-2".into());
        client.tasks.toggle_group(okena_core::tasks::GroupAxis::Project, "alpha");
        client.library.spec.folders = vec!["~/client-a/specs".into()];
        settings.spaces.push(client);
        settings.active_space = "client-a".into();

        let saved = serde_json::to_string(&settings).expect("serialize");
        let back: AppSettings = serde_json::from_str(&saved).expect("deserialize");
        assert_eq!(back.active_space, "client-a");
        let space = back.active_space();
        assert_eq!(space.connection.as_deref(), Some("linear-2"));
        assert_eq!(space.tasks.selected_count(), 1);
        assert_eq!(space.library.spec.folders, ["~/client-a/specs"]);
    }

    #[test]
    fn a_space_naming_no_connection_still_reads_the_backend_everyone_had() {
        let space = SpaceData::new("client-a", "Client A");
        assert_eq!(space.connection_id(), "linear");
    }

    #[test]
    fn a_settings_file_written_before_the_file_sidebar_opens_it_at_the_old_width() {
        // Every settings file written before QBL-428 lacks the key, and the
        // sidebar it describes was open and 280px wide. Loading one must not
        // close the sidebar or resize it.
        let loaded: AppSettings = serde_json::from_str("{}").expect("an old file still loads");
        assert!(loaded.harness_files.is_open);
        assert_eq!(loaded.harness_files.width, DEFAULT_HARNESS_FILES_WIDTH);
    }

    #[test]
    fn the_file_sidebar_survives_a_save_and_a_load() {
        let settings = AppSettings {
            harness_files: HarnessFilesSettings {
                is_open: false,
                width: 412.0,
            },
            ..Default::default()
        };
        let json = serde_json::to_string(&settings).expect("serialize");
        let loaded: AppSettings = serde_json::from_str(&json).expect("deserialize");
        assert!(!loaded.harness_files.is_open);
        assert_eq!(loaded.harness_files.width, 412.0);
    }

    #[test]
    fn a_file_sidebar_width_is_held_inside_its_bounds() {
        assert_eq!(HarnessFilesSettings::clamp_width(300.0), 300.0);
        assert_eq!(HarnessFilesSettings::clamp_width(0.0), MIN_SIDEBAR_WIDTH);
        assert_eq!(HarnessFilesSettings::clamp_width(-40.0), MIN_SIDEBAR_WIDTH);
        assert_eq!(
            HarnessFilesSettings::clamp_width(9_000.0),
            MAX_SIDEBAR_WIDTH
        );
        // A drag that divided by a zero width would otherwise lay the sidebar
        // out as nothing, with no way back to a usable size.
        assert_eq!(
            HarnessFilesSettings::clamp_width(f32::NAN),
            DEFAULT_HARNESS_FILES_WIDTH
        );
    }

    #[test]
    fn recover_keeps_valid_and_future_fields_drops_wrong_typed() {
        // (a) a valid known field, (b) a field with a wrong type, and
        // (c) a brand-new field not enumerated anywhere. Recovery must keep
        // (a) and (c) and reset only (b) to its default.
        let json = r#"{
            "font_family": "Fira Code",
            "font_size": "not-a-number",
            "some_future_setting_we_dont_know_about": {"deep": [1, 2, 3]}
        }"#;
        let recovered = recover_settings_from_json(json).unwrap();
        // (a) valid known field preserved
        assert_eq!(recovered.font_family, "Fira Code");
        // (b) wrong-typed field reset to default
        assert_eq!(recovered.font_size, default_font_size());
        // (c) the unknown future field neither breaks recovery nor pollutes a
        // known field; everything not present falls back to its serde default
        // (here `version` has no key, so it gets `default_settings_version()`).
        assert_eq!(recovered.version, default_settings_version());
        assert_eq!(recovered.cursor_blink, default_cursor_blink());
        assert_eq!(recovered.file_line_height, 1.8);
    }

    /// A temp directory removed on drop, also when an assertion fails.
    struct TestDir(std::path::PathBuf);

    impl TestDir {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("okena-settings-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn settings(&self) -> std::path::PathBuf {
            self.0.join("settings.json")
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn remote_connection(id: &str) -> RemoteConnectionConfig {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": id, "host": "127.0.0.1", "port": 19100
        }))
        .unwrap()
    }

    #[test]
    fn adding_a_remote_connection_keeps_settings_beside_a_wrong_typed_key() {
        let dir = TestDir::new();
        let path = dir.settings();
        std::fs::write(
            &path,
            r#"{
                "font_family": "Fira Code",
                "font_size": "not-a-number",
                "file_line_height": 1.4,
                "remote_connections": [{"id": "old", "name": "old", "host": "127.0.0.1", "port": 19100}]
            }"#,
        )
        .unwrap();

        update_remote_connections_at(&path, |connections| {
            connections.push(remote_connection("new"))
        })
        .unwrap();

        let saved: AppSettings =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved.font_family, "Fira Code");
        assert_eq!(saved.file_line_height, 1.4);
        assert_eq!(saved.font_size, default_font_size());
        let ids: Vec<&str> = saved
            .remote_connections
            .iter()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(ids, ["old", "new"]);
    }

    #[test]
    fn a_settings_file_that_is_not_json_is_not_overwritten() {
        let dir = TestDir::new();
        let path = dir.settings();
        let content = r#"{"font_family": "Fira Code", "#;
        std::fs::write(&path, content).unwrap();

        let result = update_remote_connections_at(&path, |connections| {
            connections.push(remote_connection("new"))
        });

        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
    }

    #[test]
    fn a_wrong_typed_remote_connection_is_not_overwritten() {
        let dir = TestDir::new();
        let path = dir.settings();
        let content = r#"{
            "font_family": "Fira Code",
            "remote_connections": [
                {"id": "a", "name": "a", "host": "127.0.0.1", "port": 19100},
                {"id": "b", "name": "b", "host": "127.0.0.1", "port": "19101"}
            ]
        }"#;
        std::fs::write(&path, content).unwrap();

        let result = update_remote_connections_at(&path, |connections| {
            connections.push(remote_connection("new"))
        });

        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
    }

    #[test]
    fn a_missing_settings_file_is_created_with_the_connection() {
        let dir = TestDir::new();
        let path = dir.settings();

        update_remote_connections_at(&path, |connections| {
            connections.push(remote_connection("new"))
        })
        .unwrap();

        let saved: AppSettings =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved.remote_connections.len(), 1);
    }

    #[test]
    fn recover_fully_valid_input_round_trips() {
        let original = AppSettings {
            font_family: "Custom Font".to_string(),
            font_size: 18.0,
            file_line_height: 1.4,
            scrollback_lines: 12000,
            ..Default::default()
        };
        let json = serde_json::to_string(&original).unwrap();
        let recovered = recover_settings_from_json(&json).unwrap();
        assert_eq!(recovered.font_family, "Custom Font");
        assert_eq!(recovered.font_size, 18.0);
        assert_eq!(recovered.file_line_height, 1.4);
        assert_eq!(recovered.scrollback_lines, 12000);
    }

    // Written by the v0.45.0 encoder from a file with user-changed values.
    const V0_45_SETTINGS: &str = include_str!("../tests/fixtures/v0.45.0/settings.json");

    #[test]
    fn v0_45_settings_load_unchanged_with_new_settings_off() {
        // Same parse and migration as the clean branch of `load_settings`.
        let loaded = migrate_settings(serde_json::from_str::<AppSettings>(V0_45_SETTINGS).unwrap());
        assert!(!loaded.expand_terminal_list_on_open);

        let fixture: serde_json::Value = serde_json::from_str(V0_45_SETTINGS).unwrap();
        // This fork's settings are at version 6 (usage/status extensions,
        // spaces, the Library), so a v0.45.0 file is migrated and rewritten.
        assert_eq!(loaded.version, SETTINGS_VERSION);

        // Re-saving keeps every v0.45.0 key and value; keys added since then
        // appear with their defaults.
        let mut expected = fixture.as_object().unwrap().clone();
        expected.insert("diff_wrap_lines".into(), false.into());
        expected.insert("expand_terminal_list_on_open".into(), false.into());
        // Same encoder as `write_settings_locked`.
        let saved: serde_json::Value =
            serde_json::from_str(&serde_json::to_string_pretty(&loaded).unwrap()).unwrap();
        let saved = saved.as_object().unwrap();
        // Every v0.45.0 key keeps its value, except the ones this fork's own
        // migrations rewrite on purpose.
        for (key, value) in &expected {
            if FORK_MIGRATED_KEYS.contains(&key.as_str()) {
                continue;
            }
            assert_eq!(saved.get(key), Some(value), "v0.45.0 key `{key}` changed");
        }
        // And the only keys it adds are the fork's.
        for key in saved.keys() {
            assert!(
                expected.contains_key(key) || FORK_ADDED_SETTINGS_KEYS.contains(&key.as_str()),
                "unexpected new settings key `{key}`"
            );
        }
    }

    #[test]
    fn agent_panel_pins_default_to_the_studio_and_round_trip() {
        let fresh: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(fresh.agent_panel_pins, vec!["studio".to_string()]);
        let none: AppSettings = serde_json::from_str(r#"{"agent_panel_pins": []}"#).unwrap();
        assert!(none.agent_panel_pins.is_empty(), "an unpinned studio stays unpinned");
        let json = serde_json::to_value(&fresh).unwrap();
        assert_eq!(json["agent_panel_pins"], serde_json::json!(["studio"]));
    }

    /// v0.45.0 keys this fork's migrations rewrite: the version itself, and
    /// the extension toggles folded into the Usage and Status extensions (v4).
    const FORK_MIGRATED_KEYS: &[&str] = &["version", "enabled_extensions", "extension_settings"];

    /// Settings keys this fork writes that v0.45.0 did not.
    const FORK_ADDED_SETTINGS_KEYS: &[&str] = &[
        "spaces",
        "agent_panel_pins",
        "active_space",
        "harness",
        "harness_files",
        "extension_settings",
        "automations",
    ];

    #[test]
    fn unset_agent_options_write_nothing() {
        let json = serde_json::to_value(HarnessConfig::default()).unwrap();
        assert!(json.get("agents").is_none(), "{json}");
    }

    #[test]
    fn agent_options_round_trip_with_cli_spellings() {
        let mut h = HarnessConfig::default();
        h.agents.claude.permission_mode = Some(ClaudePermissionMode::AcceptEdits);
        h.agents.claude.skip_permissions = true;
        h.agents.copilot.tool_permissions = Some(CopilotToolPermissions::AllowAll);
        h.agents.codex.approvals = Some(CodexApprovals::Auto);
        h.agents.codex.extra_args = vec!["--search".into()];
        h.agents.opencode.auto_approve = true;
        h.agents.opencode.model = Some("anthropic/claude-sonnet-4-5".into());
        let json = serde_json::to_value(&h).unwrap();
        assert_eq!(json["agents"]["claude"]["permission_mode"], "acceptEdits");
        assert_eq!(json["agents"]["opencode"]["auto_approve"], true);
        assert_eq!(json["agents"]["opencode"]["model"], "anthropic/claude-sonnet-4-5");
        // Only what is set is written.
        assert!(json["agents"]["copilot"].get("mode").is_none(), "{json}");
        let back: HarnessConfig = serde_json::from_value(json).unwrap();
        assert_eq!(back.agents, h.agents);
    }

    #[test]
    fn a_file_with_the_old_agent_args_loads_and_drops_them_on_save() {
        let json = r#"{"harness": {"agent_command": "claude", "agent_args": ["Work on {key}"]}}"#;
        let settings: AppSettings = serde_json::from_str(json).expect("still loads");
        assert_eq!(settings.harness.agent_command.as_deref(), Some("claude"));
        assert!(settings.harness.agents.is_unset());
        let saved = serde_json::to_string(&settings).unwrap();
        assert!(!saved.contains("agent_args"), "{saved}");
    }

    #[test]
    fn single_terminal_header_auto_hide_is_opt_in() {
        let defaults = AppSettings::default();
        assert!(!defaults.auto_hide_single_terminal_header);

        let loaded: AppSettings =
            serde_json::from_str(r#"{"auto_hide_single_terminal_header":true}"#).unwrap();
        assert!(loaded.auto_hide_single_terminal_header);
    }

    #[test]
    fn inactive_terminal_name_overlay_is_opt_in() {
        let defaults = AppSettings::default();
        assert!(!defaults.show_terminal_name_when_inactive);

        let loaded: AppSettings =
            serde_json::from_str(r#"{"show_terminal_name_when_inactive":true}"#).unwrap();
        assert!(loaded.show_terminal_name_when_inactive);
    }

    #[test]
    fn sidebar_agents_section_is_shown_by_default() {
        assert!(AppSettings::default().sidebar.show_agents);

        // Older settings files have no `show_agents` key.
        let loaded: AppSettings = serde_json::from_str(r#"{"sidebar":{"is_open":true}}"#).unwrap();
        assert!(loaded.sidebar.show_agents);

        let loaded: AppSettings =
            serde_json::from_str(r#"{"sidebar":{"show_agents":false}}"#).unwrap();
        assert!(!loaded.sidebar.show_agents);
    }

    #[test]
    fn hidden_worktrees_in_focus_are_opt_in() {
        assert!(!AppSettings::default().worktree.show_hidden_when_focused);

        let loaded: AppSettings =
            serde_json::from_str(r#"{"worktree":{"show_hidden_when_focused":true}}"#).unwrap();
        assert!(loaded.worktree.show_hidden_when_focused);
    }

    #[test]
    fn hiding_projects_without_terminals_is_opt_in() {
        assert!(!AppSettings::default().hide_projects_without_terminals);

        // Older settings files have no key; they keep today's overview.
        let loaded: AppSettings = serde_json::from_str("{}").unwrap();
        assert!(!loaded.hide_projects_without_terminals);

        let loaded: AppSettings =
            serde_json::from_str(r#"{"hide_projects_without_terminals":true}"#).unwrap();
        assert!(loaded.hide_projects_without_terminals);
    }

    #[test]
    fn closing_file_viewer_on_open_externally_is_opt_in() {
        assert!(!AppSettings::default().close_file_viewer_on_open_externally);

        // Older settings files have no key for it.
        let loaded: AppSettings = serde_json::from_str("{}").unwrap();
        assert!(!loaded.close_file_viewer_on_open_externally);

        let loaded: AppSettings =
            serde_json::from_str(r#"{"close_file_viewer_on_open_externally":true}"#).unwrap();
        assert!(loaded.close_file_viewer_on_open_externally);
    }

    #[test]
    fn option_as_meta_is_opt_in() {
        assert!(!AppSettings::default().terminal_option_as_meta);

        let loaded: AppSettings =
            serde_json::from_str(r#"{"terminal_option_as_meta":true}"#).unwrap();
        assert!(loaded.terminal_option_as_meta);
    }

    #[test]
    fn recover_clamps_out_of_range_numeric_fields() {
        // Fast path: otherwise-valid JSON, but numeric fields exceed their
        // allowed ranges. Recovery must clamp them exactly as the old
        // hand-rolled version did.
        let json = r#"{
            "font_size": 1000.0,
            "file_line_height": 10.0,
            "scrollback_lines": 999999999
        }"#;
        let recovered = recover_settings_from_json(json).unwrap();
        assert_eq!(recovered.font_size, 48.0);
        assert_eq!(recovered.file_line_height, 3.0);
        assert_eq!(recovered.scrollback_lines, MAX_SCROLLBACK_LINES);
    }

    #[test]
    fn recover_clamps_scrollback_up_to_the_floor() {
        // The lower bound matters now that `scrollback_lines` actually sizes
        // the alacritty grid: a tiny value would leave the user unable to
        // scroll back at all, and 0 would be indistinguishable from the
        // "hidden project" state the client uses to free a mirror's history.
        let recovered = recover_settings_from_json(r#"{"scrollback_lines": 10}"#).unwrap();
        assert_eq!(recovered.scrollback_lines, MIN_SCROLLBACK_LINES);
    }

    #[test]
    fn a_valid_settings_file_is_clamped_on_the_direct_parse() {
        // The direct parse in `load_settings` and a client's settings patch
        // never reach `recover_settings_from_json`; the field clamps itself.
        let parsed: AppSettings = serde_json::from_str(r#"{"scrollback_lines": 100000}"#).unwrap();
        assert_eq!(parsed.scrollback_lines, MAX_SCROLLBACK_LINES);
        let parsed: AppSettings = serde_json::from_str(r#"{"scrollback_lines": 10}"#).unwrap();
        assert_eq!(parsed.scrollback_lines, MIN_SCROLLBACK_LINES);
    }

    #[test]
    fn a_valid_settings_file_clamps_fonts_and_grace_on_the_direct_parse() {
        // Same `serde_json::from_str` the clean branch of `load_settings` runs.
        let high: AppSettings = serde_json::from_str(
            r#"{
                "font_size": 500.0,
                "line_height": 9.0,
                "ui_font_size": 100.0,
                "file_font_size": 100.0,
                "file_line_height": 9.0,
                "terminal_close_grace_secs": 86400
            }"#,
        )
        .unwrap();
        assert_eq!(high.font_size, 48.0);
        assert_eq!(high.line_height, 3.0);
        assert_eq!(high.ui_font_size, 24.0);
        assert_eq!(high.file_font_size, 24.0);
        assert_eq!(high.file_line_height, 3.0);
        assert_eq!(high.terminal_close_grace_secs, 60);

        let low: AppSettings = serde_json::from_str(
            r#"{
                "font_size": 1.0,
                "line_height": 0.1,
                "ui_font_size": 0.0,
                "file_font_size": -4.0,
                "file_line_height": 0.0,
                "terminal_close_grace_secs": 0
            }"#,
        )
        .unwrap();
        assert_eq!(low.font_size, 8.0);
        assert_eq!(low.line_height, 1.0);
        assert_eq!(low.ui_font_size, 8.0);
        assert_eq!(low.file_font_size, 8.0);
        assert_eq!(low.file_line_height, 1.0);
        // 0 disables the grace window and must survive the bound.
        assert_eq!(low.terminal_close_grace_secs, 0);
    }

    #[test]
    fn recovery_clamps_the_fields_it_keeps_when_another_key_is_dropped() {
        // A wrong-typed key forces the key-by-key slow path.
        let recovered =
            recover_settings_from_json(r#"{"font_family": 123, "font_size": 1000.0}"#).unwrap();
        assert_eq!(recovered.font_family, AppSettings::default().font_family);
        assert_eq!(recovered.font_size, 48.0);
    }

    #[test]
    fn recover_all_garbage_fields_returns_defaults() {
        // Valid JSON object, but every value has the wrong type.
        let json = r#"{
            "font_family": 123,
            "font_size": "huge",
            "cursor_blink": "yes",
            "scrollback_lines": [1, 2, 3]
        }"#;
        let recovered = recover_settings_from_json(json).unwrap();
        let defaults = AppSettings::default();
        assert_eq!(recovered.font_family, defaults.font_family);
        assert_eq!(recovered.font_size, defaults.font_size);
        assert_eq!(recovered.cursor_blink, defaults.cursor_blink);
        assert_eq!(recovered.scrollback_lines, defaults.scrollback_lines);
    }

    #[test]
    fn recover_rejects_non_object_root() {
        assert!(recover_settings_from_json("[1, 2, 3]").is_err());
        assert!(recover_settings_from_json("not json at all").is_err());
    }

    #[test]
    fn enabled_extensions_not_serialized_with_legacy_fields() {
        let mut settings = AppSettings::default();
        settings
            .enabled_extensions
            .insert("claude-code".to_string());
        let json = serde_json::to_string_pretty(&settings).unwrap();
        // Legacy bool fields should not appear in serialized output
        assert!(!json.contains("claude_code_integration"));
        assert!(!json.contains("codex_integration"));
        // enabled_extensions should be present
        assert!(json.contains("enabled_extensions"));
        assert!(json.contains("claude-code"));
    }

    #[test]
    fn whats_new_keys_default_to_unseen_and_nudging() {
        let settings: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.whats_new_seen_version, None);
        assert!(settings.show_whats_new_after_update);

        let json = serde_json::to_value(&settings).unwrap();
        assert!(json.get("whats_new_seen_version").is_none());
        assert_eq!(json["show_whats_new_after_update"], true);
    }
}

#[cfg(test)]
mod window_title_setting_tests {
    use super::AppSettings;

    #[test]
    fn older_settings_opt_out_and_enabled_preference_round_trips() {
        let mut settings: AppSettings = serde_json::from_str("{}").unwrap();
        assert!(!settings.show_active_terminal_title);
        settings.show_active_terminal_title = true;
        let loaded: AppSettings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert!(loaded.show_active_terminal_title);
    }
}
