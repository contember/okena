//! clap command tree for the agent-friendly CLI.
//!
//! [`Cli`] is the top-level parser; [`Command`] enumerates every subcommand.
//! `try_handle_cli` claims every invocation that is not a GUI launch (see
//! `StartupArgs`), so a mistyped or unknown subcommand fails here instead of
//! launching the GUI.

use clap::{Parser, Subcommand};

#[derive(Subcommand)]
pub enum AgentCmd {
    /// Report a root SessionStart hook from stdin; always exits successfully
    Report { agent: String },
    /// Inspect remembered identity without launching a process
    Show { terminal: String },
}

/// Okena CLI — control a running Okena instance over its remote HTTP API.
#[derive(Parser)]
#[command(
    name = "okena",
    version = okena_core::build_info::BUILD_INFO.version.as_str(),
    about = "Control a running Okena instance",
    disable_help_subcommand = false,
    // The binary also launches the GUI; only the subcommands below are CLI.
    after_help = "Default output is tab-separated (grep/awk friendly). Use --json for structured JSON.\nAuthentication is automatic on first use."
)]
pub struct Cli {
    /// Target window for per-window commands ("main", a full window id, or a
    /// unique id prefix). When omitted, the daemon uses its main window and
    /// attached desktops use their active window.
    #[arg(long, global = true)]
    pub window: Option<String>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Capture and inspect the conversation attached to a terminal
    Agent {
        #[command(subcommand)]
        cmd: AgentCmd,
    },
    // ── KEPT (reimplemented under clap) ──────────────────────────────────────
    /// Generate a pairing code for remote clients
    Pair,
    /// Server health check
    Health {
        /// Output JSON instead of the default plain text
        #[arg(long)]
        json: bool,
    },
    /// Print raw workspace state (JSON)
    State,
    /// Execute a raw action (JSON ActionRequest)
    ///
    /// Escape hatch for actions without a dedicated subcommand. The body is a
    /// snake_case-tagged object like `{"action":"focus_terminal", ...}`. See
    /// `okena skill show` for the action surface and `okena state` for the ids.
    Action {
        /// The JSON ActionRequest body
        json: String,
    },
    /// List services and their status
    Services {
        /// Optional project filter (id / name)
        project: Option<String>,
        /// Output JSON instead of the default plain text
        #[arg(long)]
        json: bool,
    },
    /// Start / stop / restart a service
    Service {
        #[command(subcommand)]
        cmd: ServiceCmd,
    },
    /// Claude Code / Codex rate-limit usage measured by the daemon
    ///
    /// Default: one tab-separated line per window: provider, status, window
    /// id, used percent, reset time (Unix epoch seconds, empty if unknown). A provider
    /// without windows prints provider, status and the error, if any.
    ///
    /// While the host routes Claude through its AI proxy, Claude prints the
    /// account pool instead, as the desktop shows it: `claude pool today
    /// <3h00m left | 45m over>`, `claude pool nonstop <3h10m | 7d+ | out, 2h>`,
    /// and one line per account: label, plan size, 5h and 7d used percent,
    /// why it is blocked and until when (Unix epoch seconds); empty fields if
    /// unknown or not blocked.
    Usage {
        /// Output the raw `GET /v1/usage` JSON
        #[arg(long)]
        json: bool,
    },
    /// The AI proxy's Claude account pool
    Ai {
        #[command(subcommand)]
        cmd: AiCmd,
    },
    /// Processes the daemon looks after (orphaned dev servers and the like)
    Processes {
        #[command(subcommand)]
        cmd: ProcessesCmd,
    },
    /// Identify the current terminal and project (uses $OKENA_TERMINAL_ID)
    Whoami {
        /// Output JSON instead of the default plain text
        #[arg(long)]
        json: bool,
    },

    // ── Orientation ──────────────────────────────────────────────────────────
    /// Compact overview of windows, projects and layout
    Ls {
        /// Output JSON instead of the default plain text
        #[arg(long)]
        json: bool,
    },
    /// Desktop window presentation
    Window {
        #[command(subcommand)]
        cmd: WindowCmd,
    },

    // ── Projects ─────────────────────────────────────────────────────────────
    /// Project operations
    Project {
        #[command(subcommand)]
        cmd: ProjectCmd,
    },
    /// Worktree operations
    Worktree {
        #[command(subcommand)]
        cmd: WorktreeCmd,
    },
    /// Folder operations
    Folder {
        #[command(subcommand)]
        cmd: FolderCmd,
    },
    /// Project / worktree statuses and the status board's columns
    Status {
        #[command(subcommand)]
        cmd: StatusCmd,
    },
    /// Terminal & layout operations
    Term {
        #[command(subcommand)]
        cmd: TermCmd,
    },

    // ── I/O (the agent loop) ─────────────────────────────────────────────────
    /// Send raw text to a terminal (no trailing newline)
    Send {
        /// Terminal address (id, project/name, or project:index)
        terminal: String,
        /// Text to send (joined with spaces)
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        text: Vec<String>,
    },
    /// Run a command in a terminal (sends text + Enter)
    ///
    /// With --wait the command finishes synchronously and the CLI exits with
    /// its status. Because the command is a trailing arg, --wait/--timeout must
    /// come *before* the terminal: `okena run --wait <term> <cmd>`.
    Run {
        /// Block until the command finishes, then exit with its status.
        /// Non-interactive commands only (appends a completion marker).
        #[arg(long)]
        wait: bool,
        /// With --wait: seconds to wait for completion before giving up.
        #[arg(long, default_value_t = 300)]
        timeout: u64,
        /// Terminal address (id, project/name, or project:index)
        terminal: String,
        /// Command to run (joined with spaces)
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        command: Vec<String>,
    },
    /// Send a special key to a terminal
    Key {
        /// Terminal address (id, project/name, or project:index)
        terminal: String,
        /// Key name: enter, esc, tab, up/down/left/right, home, end, pageup,
        /// pagedown, backspace, delete, or a ctrl-<a-z> chord (e.g. ctrl-c, ctrl-l)
        key: String,
    },
    /// Read the visible content of a terminal, or with --scrollback its last rows
    Read {
        /// Terminal address (id, project/name, or project:index)
        terminal: String,
        /// Read the last N rows, scrollback included, instead of the visible
        /// screen (for content taller than the pane)
        #[arg(long, value_name = "N")]
        scrollback: Option<std::num::NonZeroU32>,
        /// Output JSON instead of the default plain text
        #[arg(long)]
        json: bool,
    },

    /// Print or install the agent skill (a concise CLI reference for agents)
    Skill {
        #[command(subcommand)]
        cmd: SkillCmd,
    },

    /// Inspect or change app settings
    Settings {
        #[command(subcommand)]
        cmd: SettingsCmd,
    },
    /// Inspect or change the theme (incl. editing a custom theme)
    Theme {
        #[command(subcommand)]
        cmd: ThemeCmd,
    },
    /// List or invoke command-palette actions
    #[command(name = "command")]
    Cmd {
        #[command(subcommand)]
        cmd: PaletteCmd,
    },
    /// Inspect updates or install a version from the selected update channel's history
    Update {
        #[command(subcommand)]
        cmd: UpdateCmd,
    },

    /// Follow and steer the `claude` sessions running in terminals
    Claude {
        #[command(subcommand)]
        cmd: ClaudeCmd,
    },

    /// Claude Code integration for remote clients; run by `claude`, not by people
    #[command(name = crate::CLAUDE_REMOTE_SUBCOMMAND, hide = true)]
    ClaudeRemote {
        #[command(subcommand)]
        cmd: ClaudeRemoteCmd,
    },
}

#[derive(Subcommand)]
pub enum ClaudeCmd {
    /// List terminals whose `claude` is connected (or has an open dialog)
    Ls {
        /// Output JSON instead of tab-separated text
        #[arg(long)]
        json: bool,
    },
    /// Run `claude` in a terminal at a shell prompt, wait until it connects
    /// and send the first prompt; prints terminal, session_id and delivery
    Start {
        /// Terminal address (id, project/name, or project:index)
        terminal: String,
        /// File with the first prompt
        #[arg(long)]
        prompt_file: Option<std::path::PathBuf>,
        /// Accept the "trust this folder" dialog (else fail while it is shown)
        #[arg(long)]
        trust: bool,
        /// Also wait until the first prompt's turn ends or a dialog opens
        #[arg(long, requires = "prompt_file")]
        wait: bool,
        /// Seconds to wait for `claude` to connect
        #[arg(long, default_value_t = 60)]
        timeout: u64,
        /// Seconds `--wait` waits for the turn; exit 1 with `state timeout` after
        #[arg(long, default_value_t = 3600, requires = "wait")]
        wait_timeout: u64,
        /// Output JSON instead of tab-separated text
        #[arg(long)]
        json: bool,
        /// Arguments for `claude` itself, after `--` (e.g. `-- --model opus
        /// --resume <id>`); quoted for a POSIX shell in the pane
        #[arg(last = true, value_name = "CLAUDE_ARGS")]
        claude_args: Vec<String>,
    },
    /// Show a session's status and open dialogs
    Show {
        /// Terminal address (id, project/name, or project:index)
        terminal: String,
        /// Output JSON instead of tab-separated text
        #[arg(long)]
        json: bool,
    },
    /// Print the terminal that runs a Claude session
    Find {
        /// Claude session id (`session_id` from `claude show`/`start`)
        session: String,
        /// Output the session like `claude show --json`
        #[arg(long)]
        json: bool,
    },
    /// List the session's subagents (ids for `claude log --agent`)
    Subagents {
        /// Terminal address (id, project/name, or project:index)
        terminal: String,
        /// Output JSON instead of tab-separated text
        #[arg(long)]
        json: bool,
    },
    /// Print a transcript page and the cursor for the next one
    Log {
        /// Terminal address (id, project/name, or project:index)
        terminal: String,
        /// Cursor printed by the previous `log`; omit for the whole transcript
        #[arg(long, conflicts_with = "before")]
        cursor: Option<String>,
        /// Older cursor printed by a `log` (`older`): the page before it
        #[arg(long)]
        before: Option<String>,
        /// Read this subagent's transcript instead of the session's
        #[arg(long)]
        agent: Option<String>,
        /// Output JSON instead of tab-separated text
        #[arg(long)]
        json: bool,
    },
    /// Send a prompt to the session; prints how it was delivered
    Prompt {
        /// Terminal address (id, project/name, or project:index)
        terminal: String,
        /// Refuse unless the pane still runs this Claude session (`session_id`
        /// from `claude show`/`start`); goes before the text
        #[arg(long)]
        session: Option<String>,
        /// Prompt text (joined with spaces)
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        text: Vec<String>,
    },
    /// Answer an open dialog (permission, AskUserQuestion, plan approval)
    Answer {
        /// Terminal address (id, project/name, or project:index)
        terminal: String,
        /// Dialog id from `claude show`
        dialog: String,
        decision: ClaudeDecisionArg,
        /// With allow: also allow for the rest of the session
        #[arg(long)]
        always: bool,
        /// With deny: the reason Claude sees
        #[arg(long)]
        message: Option<String>,
        /// With answer: JSON object of question text -> chosen label or free text
        #[arg(long)]
        answers: Option<String>,
    },
    /// Interrupt the running turn (sends Escape to the terminal)
    Interrupt {
        /// Terminal address (id, project/name, or project:index)
        terminal: String,
    },
}

#[derive(Subcommand)]
pub enum WindowCmd {
    /// Arrange a window's projects as columns, rows or a grid of tiles.
    /// Applies to the --window target, else the active desktop window.
    Layout {
        mode: LayoutModeArg,
        /// Minimum grid tile width in px (app setting `min_tile_width`)
        #[arg(long, value_parser = tile_size)]
        min_width: Option<f32>,
        /// Minimum grid tile height in px (app setting `min_tile_height`)
        #[arg(long, value_parser = tile_size)]
        min_height: Option<f32>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum WorktreeLayoutArg {
    /// One terminal
    Single,
    /// The parent project's layout
    Parent,
}

impl From<WorktreeLayoutArg> for okena_core::api::WorktreeLayout {
    fn from(arg: WorktreeLayoutArg) -> Self {
        match arg {
            WorktreeLayoutArg::Single => Self::Single,
            WorktreeLayoutArg::Parent => Self::Parent,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum LayoutModeArg {
    Columns,
    Rows,
    Grid,
}

impl LayoutModeArg {
    pub fn mode(self) -> okena_core::types::ProjectLayoutMode {
        use okena_core::types::ProjectLayoutMode;
        match self {
            LayoutModeArg::Columns => ProjectLayoutMode::Columns,
            LayoutModeArg::Rows => ProjectLayoutMode::Rows,
            LayoutModeArg::Grid => ProjectLayoutMode::Grid,
        }
    }
}

/// The range the settings panel allows for a tile size.
fn tile_size(raw: &str) -> Result<f32, String> {
    let value: f32 = raw.parse().map_err(|_| format!("not a number: {raw}"))?;
    if (100.0..=4000.0).contains(&value) {
        Ok(value)
    } else {
        Err("must be between 100 and 4000".to_string())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum ClaudeDecisionArg {
    Allow,
    Deny,
    Answer,
}

#[derive(Subcommand)]
pub enum ClaudeRemoteCmd {
    /// Forward a Claude Code hook (JSON on stdin) to the daemon
    Hook {
        #[command(subcommand)]
        cmd: ClaudeHookCmd,
    },
    /// MCP stdio server that delivers remote prompts as channel messages
    Channel,
}

#[derive(Subcommand)]
pub enum ClaudeHookCmd {
    /// `PermissionRequest` hook: wait for a remote decision and print it
    Permission,
    /// Any other hook event: report it to the daemon
    Event,
}

#[derive(Subcommand)]
pub enum UpdateCmd {
    /// Show updater state for the running daemon
    Status {
        /// Output JSON instead of tab-separated text
        #[arg(long)]
        json: bool,
    },
    /// List earlier builds from the selected update channel
    List {
        /// Output JSON instead of tab-separated text
        #[arg(long, conflicts_with = "quiet")]
        json: bool,
        /// Print only versions or nightly tags, one per line
        #[arg(short, long, conflicts_with = "json")]
        quiet: bool,
    },
    /// Download and install the latest release, optionally restarting into it
    Install {
        /// Restart the daemon and every desktop on this host into the update;
        /// this ends terminal sessions
        #[arg(long)]
        restart: bool,
        /// Output JSON instead of tab-separated text
        #[arg(long)]
        json: bool,
    },
    /// Download and install an earlier release from the selected update channel
    Revert {
        /// Stable version without the leading v, or an exact nightly tag
        version: String,
        /// Keep the current config despite possible incompatibility
        #[arg(long)]
        keep_config: bool,
        /// Preview the binary and config changes without applying them
        #[arg(long)]
        dry_run: bool,
        /// Apply without an interactive confirmation
        #[arg(long)]
        yes: bool,
        /// Restart the daemon after installation; this ends terminal sessions
        #[arg(long)]
        restart: bool,
        /// Output JSON instead of human-readable text
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
pub enum SettingsCmd {
    /// Show current settings (optionally a single dotted key, e.g. sidebar.width)
    Show {
        /// Dotted key path; omit for the whole settings object
        key: Option<String>,
    },
    /// Show the settings schema (every key with its default value)
    Schema,
    /// Set a setting: a dotted key to a JSON value (bare strings are allowed)
    Set {
        /// Dotted key path (e.g. font_size, sidebar.width)
        key: String,
        /// JSON value (e.g. 16, true, "JetBrains Mono"); bare text → string
        value: String,
    },
}

#[derive(Subcommand)]
pub enum ThemeCmd {
    /// List built-in and custom themes
    List {
        /// Output JSON instead of the default plain text
        #[arg(long)]
        json: bool,
    },
    /// Print a theme as an editable JSON blob (the active theme if id omitted)
    Show {
        /// Theme id: a built-in mode (dark/light/…) or a custom id
        id: Option<String>,
    },
    /// Activate a theme (built-in mode or custom id)
    Set {
        /// Theme id: auto/dark/light/pastel-dark/high-contrast or a custom id
        id: String,
    },
    /// Write a custom theme from a full JSON blob and (by default) activate it
    Save {
        /// Custom theme id (becomes the file name stem)
        id: String,
        /// The full CustomThemeConfig JSON; omit or '-' to read stdin
        json: Option<String>,
        /// Write the file but don't switch to it
        #[arg(long)]
        no_activate: bool,
    },
}

#[derive(Subcommand)]
pub enum PaletteCmd {
    /// List invokable commands (name, description, category)
    List {
        /// Output JSON instead of the default plain text
        #[arg(long)]
        json: bool,
    },
    /// Invoke a command by name (e.g. ToggleSidebar, NewWindow, ZoomIn)
    Run {
        /// Action name from `okena command list`
        name: String,
    },
}

#[derive(Subcommand)]
pub enum SkillCmd {
    /// Print the skill markdown to stdout
    Show,
    /// Install the skill as a Claude Code skill (SKILL.md)
    Install {
        /// Install for the current user: ~/.claude/skills/okena (default)
        #[arg(long)]
        user: bool,
        /// Install into the current project: ./.claude/skills/okena
        #[arg(long, conflicts_with = "user")]
        project: bool,
    },
}

#[derive(Subcommand)]
pub enum AiCmd {
    /// Login state of each pool account, without credentials
    ///
    /// One tab-separated line per account: id, label, email, login time, last
    /// successful token refresh (Unix epoch seconds; empty if unknown) and
    /// state: `ok`, `expiring` (login at least 25 days old: log in again soon)
    /// or `rejected` (the provider no longer accepts the login).
    Accounts {
        /// Output a JSON array instead
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
pub enum ProcessesCmd {
    /// Orphaned processes whose deleted working directory lay in a project,
    /// a worktree directory or a removed checkout (dry run by default)
    ///
    /// One tab-separated line per process: pid, name, cwd, argv. With
    /// `--kill`: pid, outcome (`terminated`, `killed`, `survived`, `gone`,
    /// `skipped`), name, cwd, argv. Only detached processes whose parent is
    /// gone qualify; never listed: processes younger than 60 s, ones attached
    /// to a live terminal, apps from an `.app` bundle, and protected programs
    /// (Okena, Claude, Codex, Docker, terminal multiplexers, editors,
    /// browsers, and `process_sweep.protected_names`).
    Orphans {
        /// Stop them: SIGTERM, then SIGKILL after 3 s
        #[arg(long)]
        kill: bool,
        /// Output the daemon's JSON reply instead
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
pub enum ServiceCmd {
    /// Start a service
    Start {
        /// Service name (see `okena services`)
        name: String,
        /// Project (id / name); omit to use the only / focused project
        project: Option<String>,
        /// Output JSON instead of the default plain text
        #[arg(long)]
        json: bool,
    },
    /// Stop a service
    Stop {
        /// Service name (see `okena services`)
        name: String,
        /// Project (id / name); omit to use the only / focused project
        project: Option<String>,
        /// Output JSON instead of the default plain text
        #[arg(long)]
        json: bool,
    },
    /// Restart a service
    Restart {
        /// Service name (see `okena services`)
        name: String,
        /// Project (id / name); omit to use the only / focused project
        project: Option<String>,
        /// Output JSON instead of the default plain text
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
pub enum ProjectCmd {
    /// Add a project at <path>
    ///
    /// A path in a linked git worktree goes under the project of its
    /// repository's main checkout, like a worktree Okena created.
    Add {
        /// Path to the project directory (relative paths resolve against CWD)
        path: String,
        /// Display name (defaults to the path's basename; a nested worktree
        /// shows its branch)
        #[arg(long)]
        name: Option<String>,
        /// Add hidden (not shown in the overview)
        #[arg(long)]
        hidden: bool,
        /// Move into a folder (by name or id) after adding; implies --top-level
        #[arg(long)]
        folder: Option<String>,
        /// Add a linked worktree as its own project instead of under the
        /// project of its repository
        #[arg(long)]
        top_level: bool,
    },
    /// Clone a git repository and add the checkout as a project
    Clone {
        /// Repository URL (anything `git clone` accepts)
        url: String,
        /// Parent directory to clone into (defaults to the CWD)
        #[arg(long)]
        into: Option<String>,
        /// Directory name inside the parent (defaults to the repo name)
        #[arg(long)]
        dir: Option<String>,
        /// Display name (defaults to the directory name)
        #[arg(long)]
        name: Option<String>,
        /// Add hidden (not shown in the overview)
        #[arg(long)]
        hidden: bool,
        /// Move into a folder (by name or id) after adding
        #[arg(long)]
        folder: Option<String>,
    },
    /// Remove a project (unlinks it from Okena; the folder on disk is kept)
    Rm {
        /// Project (id / name / path)
        project: String,
    },
    /// Show a project in the overview
    ///
    /// Applies to the daemon's own view (web, TUI, `okena ls`) and to every
    /// attached desktop, in the --window target or else its active window.
    Show {
        /// Project (id / name / path)
        project: String,
    },
    /// Hide a project from the overview
    ///
    /// Applies to the daemon's own view (web, TUI, `okena ls`) and to every
    /// attached desktop, in the --window target or else its active window.
    Hide {
        /// Project (id / name / path)
        project: String,
    },
    /// Rename a project
    Rename {
        /// Project (id / name / path)
        project: String,
        /// New display name
        name: String,
    },
    /// Set a project's color
    Color {
        /// Project (id / name / path)
        project: String,
        /// Color (default, red, orange, yellow, lime, green, teal, cyan, blue, indigo, purple, pink)
        color: String,
    },
    /// Focus a project's first terminal
    Focus {
        /// Project (id / name / path)
        project: String,
    },
    /// Move a project under a parent as one of its worktrees, keeping its
    /// terminals running
    ///
    /// The project must be in a linked git worktree of the repository whose
    /// main checkout holds <parent>. Nothing on disk changes.
    SetParent {
        /// Project to move (id / name / path)
        project: String,
        /// New parent project (id / name / path)
        #[arg(required_unless_present = "top_level", conflicts_with = "top_level")]
        parent: Option<String>,
        /// Make it a top-level project again
        #[arg(long)]
        top_level: bool,
    },
}

#[derive(Subcommand)]
pub enum WorktreeCmd {
    /// Create a worktree from a branch. Attached desktops show it in the
    /// --window target only, else in the first window showing the parent.
    Add {
        /// Parent project (id / name / path)
        project: String,
        /// Branch name
        branch: String,
        /// Create the branch if it doesn't exist; a branch only on origin
        /// becomes a local branch tracking it
        #[arg(long)]
        new_branch: bool,
        /// Block until the checkout and its terminals exist; print the first
        /// terminal id too, exit 1 with the reason if creation fails
        #[arg(long)]
        wait: bool,
        /// Terminals to start with: one (`single`) or the parent's layout
        #[arg(long, value_enum)]
        layout: Option<WorktreeLayoutArg>,
        /// Name the worktree's first terminal
        #[arg(long, value_parser = clap::builder::NonEmptyStringValueParser::new())]
        name: Option<String>,
    },
    /// Remove a worktree project
    Rm {
        /// Worktree project (id / name / path)
        worktree: String,
        /// Remove even with uncommitted changes / unmerged work
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
pub enum FolderCmd {
    /// Create a folder
    Add {
        /// Folder name
        name: String,
    },
    /// Delete a folder
    Rm {
        /// Folder (id / name)
        folder: String,
    },
    /// Rename a folder
    Rename {
        /// Folder (id / name)
        folder: String,
        /// New folder name
        name: String,
    },
}

/// A project or worktree to address. Omitted, it is the project of the
/// terminal the CLI runs in (`$OKENA_TERMINAL_ID`).
const STATUS_PROJECT_HELP: &str = "Project or worktree (id / name / path); omit for the one \
     this terminal belongs to";

#[derive(Subcommand)]
pub enum StatusCmd {
    /// List projects with their status, in board order (the columns, with no
    /// status at its set position, last by default)
    ///
    /// Default: tab-separated `name, column name, column id`; both column
    /// fields are empty without a status, the name is empty for a removed
    /// column's id. `--json` adds the columns, whether the board is on, and
    /// the No status color and 1-based position.
    Ls {
        /// Only this project's family: its parent and the parent's worktrees
        /// (id / name / path)
        project: Option<String>,
        /// Output JSON instead of the default plain text
        #[arg(long)]
        json: bool,
    },
    /// Print a project's status as `column name, column id` (nothing when unset)
    Get {
        #[arg(help = STATUS_PROJECT_HELP)]
        project: Option<String>,
        /// Output JSON instead of the default plain text
        #[arg(long)]
        json: bool,
    },
    /// Set a project's or worktree's status
    Set {
        /// Column id or name (see `okena status column ls`)
        column: String,
        #[arg(help = STATUS_PROJECT_HELP)]
        project: Option<String>,
    },
    /// Clear a project's or worktree's status
    Clear {
        #[arg(help = STATUS_PROJECT_HELP)]
        project: Option<String>,
    },
    /// Show a project family's columns in status lanes, or flatten them
    ///
    /// Desktop presentation: attached desktops apply it in the --window target,
    /// else their active window. A worktree addresses its parent's family.
    /// `--overview` switches the overview's lanes instead (no project focused:
    /// every visible column grouped by status), a separate switch per window.
    Lanes {
        state: OnOffArg,
        #[arg(help = STATUS_PROJECT_HELP)]
        project: Option<String>,
        /// The overview's lanes instead of a project family's
        #[arg(long, conflicts_with = "project")]
        overview: bool,
    },
    /// Turn the status board on (Settings > General > Status Board)
    Enable,
    /// Turn the status board off; statuses and columns are kept
    Disable,
    /// List or edit the board's columns
    Column {
        #[command(subcommand)]
        cmd: StatusColumnCmd,
    },
}

#[derive(Subcommand)]
pub enum StatusColumnCmd {
    /// List the columns in board order: `id, name, color`
    Ls {
        /// Output JSON instead of the default plain text
        #[arg(long)]
        json: bool,
    },
    /// Add a column at the end; prints its new id
    Add {
        /// Column name (unique, case-insensitive)
        name: String,
        /// Color (default, red, orange, yellow, lime, green, teal, cyan, blue, indigo, purple, pink)
        #[arg(long)]
        color: Option<String>,
    },
    /// Rename a column; its id, and so every status in it, stays
    Rename {
        /// Column id or name
        column: String,
        /// New name (unique, case-insensitive)
        name: String,
    },
    /// Set a column's color
    Color {
        /// Column id or name
        column: String,
        /// Color (default, red, orange, yellow, lime, green, teal, cyan, blue, indigo, purple, pink)
        color: String,
    },
    /// Move a column to a position (1 = first)
    Move {
        /// Column id or name
        column: String,
        /// Target position, 1-based
        #[arg(value_parser = clap::value_parser!(usize))]
        position: usize,
    },
    /// Remove a column; projects in it keep the id and show as No status
    Rm {
        /// Column id or name
        column: String,
    },
    /// Print or set the color and position of the No status group (its lane
    /// spine and sidebar caption); not a column, so it cannot be renamed
    NoStatus {
        /// Color (default, red, orange, yellow, lime, green, teal, cyan, blue, indigo, purple, pink); omit both to print `color<TAB>position`
        color: Option<String>,
        /// Position in the board order, 1-based (columns + 1 = last)
        #[arg(long, value_parser = clap::value_parser!(usize))]
        position: Option<usize>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum OnOffArg {
    On,
    Off,
}

#[derive(Subcommand)]
pub enum TermCmd {
    /// List terminals
    Ls {
        /// Optional project filter (id / name / path)
        project: Option<String>,
        /// Output JSON instead of the default plain text
        #[arg(long)]
        json: bool,
    },
    /// Create a new terminal in a project
    New {
        /// Project (id / name / path)
        project: String,
    },
    /// Close a terminal
    Close {
        /// Terminal address (id, project/name, or project:index)
        terminal: String,
    },
    /// Focus a terminal
    Focus {
        /// Terminal address (id, project/name, or project:index)
        terminal: String,
    },
    /// Rename a terminal
    Rename {
        /// Terminal address (id, project/name, or project:index)
        terminal: String,
        /// New terminal name
        name: String,
    },
    /// Split a terminal: h = stacked top/bottom, v = side by side left/right
    Split {
        /// Terminal address (id, project/name, or project:index)
        terminal: String,
        /// h = horizontal split (new pane below, panes stacked top/bottom);
        /// v = vertical split (new pane to the right, panes side by side)
        direction: String,
    },
    /// Add a tab next to a terminal
    Tab {
        /// Terminal address (id, project/name, or project:index)
        terminal: String,
    },
    /// Toggle a terminal's minimized state
    Minimize {
        /// Terminal address (id, project/name, or project:index)
        terminal: String,
    },
    /// Fullscreen a terminal (or exit fullscreen with --off)
    ///
    /// Attached desktops apply it in the --window target or else their active
    /// window.
    Fullscreen {
        /// Terminal address (id, project/name, or project:index)
        terminal: String,
        /// Exit fullscreen instead
        #[arg(long)]
        off: bool,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory as _;

    #[test]
    fn both_advertised_version_forms_report_the_app_version() {
        let version = Cli::command()
            .get_version()
            .expect("clap needs version metadata or `-V` is an unknown argument")
            .to_string();
        assert_eq!(version, okena_core::build_info::BUILD_INFO.version);
        // The workspace version is the shipped app version; a per-crate 0.1.0
        // here would report a version no release ever had.
        assert_ne!(version, "0.1.0");

        for form in ["-V", "--version"] {
            let kind = Cli::try_parse_from(["okena", form])
                .err()
                .map(|e| e.kind())
                .expect("version exits via an error");
            assert_eq!(kind, clap::error::ErrorKind::DisplayVersion, "{form}");
        }
    }

    #[test]
    fn version_flags_as_the_first_payload_token_are_forwarded() {
        for flag in ["--version", "-V"] {
            for command in ["run", "send"] {
                let cli = Cli::try_parse_from(["okena", command, "t1", flag])
                    .unwrap_or_else(|error| panic!("{command} must forward {flag}: {error}"));
                let payload = match cli.command {
                    Command::Run { command, .. } => command,
                    Command::Send { text, .. } => text,
                    _ => panic!("expected run or send"),
                };
                assert_eq!(payload, [flag]);
            }
            let cli = Cli::try_parse_from(["okena", "claude", "prompt", "t1", flag])
                .unwrap_or_else(|error| panic!("claude prompt must forward {flag}: {error}"));
            match cli.command {
                Command::Claude {
                    cmd: ClaudeCmd::Prompt { text, .. },
                } => assert_eq!(text, [flag]),
                _ => panic!("expected claude prompt"),
            }
            let cli = Cli::try_parse_from(["okena", "claude", "start", "t1", "--", flag])
                .unwrap_or_else(|error| panic!("claude start must forward {flag}: {error}"));
            match cli.command {
                Command::Claude {
                    cmd: ClaudeCmd::Start { claude_args, .. },
                } => assert_eq!(claude_args, [flag]),
                _ => panic!("expected claude start"),
            }
        }
    }

    #[test]
    fn project_set_parent_takes_a_parent_or_top_level_but_not_both() {
        let parent_of = |args: &[&str]| {
            let cli = Cli::try_parse_from(args).expect("parses");
            let Command::Project {
                cmd:
                    ProjectCmd::SetParent {
                        project,
                        parent,
                        top_level,
                    },
            } = cli.command
            else {
                panic!("expected project set-parent");
            };
            (project, parent, top_level)
        };
        assert_eq!(
            parent_of(&["okena", "project", "set-parent", "wt", "repo"]),
            ("wt".to_string(), Some("repo".to_string()), false)
        );
        assert_eq!(
            parent_of(&["okena", "project", "set-parent", "wt", "--top-level"]),
            ("wt".to_string(), None, true)
        );
        for bad in [
            &["okena", "project", "set-parent", "wt"][..],
            &[
                "okena",
                "project",
                "set-parent",
                "wt",
                "repo",
                "--top-level",
            ],
        ] {
            assert!(Cli::try_parse_from(bad).is_err(), "{bad:?}");
        }

        let cli = Cli::try_parse_from(["okena", "project", "add", ".", "--top-level"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Project {
                cmd: ProjectCmd::Add {
                    top_level: true,
                    ..
                }
            }
        ));
    }

    #[test]
    fn window_layout_parses_mode_sizes_and_window() {
        let cli = Cli::try_parse_from([
            "okena",
            "window",
            "layout",
            "grid",
            "--min-width",
            "700",
            "--min-height",
            "300",
            "--window",
            "main",
        ])
        .unwrap();
        assert_eq!(cli.window.as_deref(), Some("main"));
        let Command::Window {
            cmd:
                WindowCmd::Layout {
                    mode,
                    min_width,
                    min_height,
                },
        } = cli.command
        else {
            panic!("expected window layout");
        };
        assert_eq!(mode.mode(), okena_core::types::ProjectLayoutMode::Grid);
        assert_eq!((min_width, min_height), (Some(700.0), Some(300.0)));

        for bad in [
            vec!["okena", "window", "layout", "diagonal"],
            vec!["okena", "window", "layout", "grid", "--min-width", "50"],
            vec!["okena", "window", "layout", "grid", "--min-height", "tall"],
        ] {
            assert!(Cli::try_parse_from(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn read_takes_a_positive_scrollback_row_count() {
        let cli = Cli::try_parse_from(["okena", "read", "--scrollback", "200", "p:0"]).unwrap();
        let Command::Read {
            terminal,
            scrollback,
            json,
        } = cli.command
        else {
            panic!("expected read");
        };
        assert_eq!(
            (terminal.as_str(), scrollback.map(|n| n.get()), json),
            ("p:0", Some(200), false)
        );

        let Command::Read { scrollback, .. } = Cli::try_parse_from(["okena", "read", "p:0"])
            .unwrap()
            .command
        else {
            panic!("expected read");
        };
        assert_eq!(scrollback, None);

        for bad in ["0", "-5", "many"] {
            assert!(
                Cli::try_parse_from(["okena", "read", "--scrollback", bad, "p:0"]).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn command_tree_is_well_formed() {
        // clap runs its internal consistency debug-asserts here; a malformed
        // command tree would panic.
        Cli::command().debug_assert();
    }

    #[test]
    fn claude_remote_is_hidden_from_help() {
        assert_eq!(crate::CLAUDE_REMOTE_SUBCOMMAND, "claude-remote");
        let command = Cli::command();
        let claude_remote = command
            .find_subcommand(crate::CLAUDE_REMOTE_SUBCOMMAND)
            .expect("claude-remote is declared");
        assert!(claude_remote.is_hide_set());
    }

    #[test]
    fn parses_representative_commands() {
        // A spread of forms, including the global --window flag and trailing args.
        assert!(Cli::try_parse_from(["okena", "ls", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "term", "split", "p/sh", "h"]).is_ok());
        assert!(
            Cli::try_parse_from(["okena", "project", "focus", "Proj", "--window", "main"]).is_ok()
        );
        assert!(Cli::try_parse_from(["okena", "send", "t1", "echo", "hi"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "run", "t1", "ls", "-la"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "key", "t1", "ctrl-c"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "update", "list", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "update", "install", "--restart", "--json"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "okena",
                "update",
                "revert",
                "0.26.0",
                "--keep-config",
                "--dry-run",
                "--restart",
                "--json",
            ])
            .is_ok()
        );
        // `run --wait` flags precede the trailing command (trailing_var_arg).
        assert!(Cli::try_parse_from(["okena", "run", "--wait", "t1", "make"]).is_ok());
        assert!(
            Cli::try_parse_from(["okena", "run", "--wait", "--timeout", "60", "t1", "make"])
                .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "okena", "worktree", "add", "p", "feat", "--wait", "--layout", "single", "--name",
                "agent"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from(["okena", "worktree", "add", "p", "feat", "--layout", "grid"])
                .is_err()
        );
        assert!(
            Cli::try_parse_from(["okena", "worktree", "add", "p", "feat", "--name", ""]).is_err()
        );
        assert!(Cli::try_parse_from(["okena", "status", "ls", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "status", "ls", "proj"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "status", "get"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "status", "set", "review"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "status", "set", "review", "feat-x"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "status", "set"]).is_err());
        assert!(Cli::try_parse_from(["okena", "status", "clear", "feat-x"]).is_ok());
        assert!(
            Cli::try_parse_from(["okena", "status", "lanes", "on", "p", "--window", "main"])
                .is_ok()
        );
        assert!(Cli::try_parse_from(["okena", "status", "lanes", "maybe"]).is_err());
        assert!(
            Cli::try_parse_from([
                "okena",
                "status",
                "lanes",
                "on",
                "--overview",
                "--window",
                "main"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from(["okena", "status", "lanes", "on", "p", "--overview"]).is_err(),
            "the overview has no project"
        );
        assert!(Cli::try_parse_from(["okena", "status", "enable"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "status", "column", "ls"]).is_ok());
        assert!(
            Cli::try_parse_from(["okena", "status", "column", "add", "QA", "--color", "teal"])
                .is_ok()
        );
        assert!(Cli::try_parse_from(["okena", "status", "column", "move", "qa", "1"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "status", "column", "move", "qa", "x"]).is_err());
        assert!(Cli::try_parse_from(["okena", "status", "column", "rm", "qa"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "status", "column", "no-status"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "status", "column", "no-status", "blue"]).is_ok());
        assert!(
            Cli::try_parse_from(["okena", "status", "column", "no-status", "--position", "1"])
                .is_ok()
        );
        assert!(Cli::try_parse_from(["okena", "skill", "show"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "skill", "install", "--project"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "settings", "show"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "settings", "show", "sidebar.width"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "settings", "set", "font_size", "16"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "theme", "list", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "theme", "set", "dark"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "theme", "save", "mine", "--no-activate"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "command", "list"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "okena",
                "command",
                "run",
                "ToggleSidebar",
                "--window",
                "main"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["okena", "claude", "ls", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "claude", "log", "p:0", "--cursor", "s:12"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "claude", "prompt", "p:0", "-n", "fix it"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "okena", "claude", "answer", "p:0", "d1", "allow", "--always"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["okena", "claude", "answer", "p:0", "d1", "maybe"]).is_err());
        assert!(Cli::try_parse_from(["okena", "claude", "prompt", "p:0"]).is_err());
        assert!(Cli::try_parse_from(["okena", "claude", "find", "s1", "--json"]).is_ok());
        let prompt = |args: &[&str]| match Cli::try_parse_from(args).map(|cli| cli.command) {
            Ok(Command::Claude {
                cmd: ClaudeCmd::Prompt { session, text, .. },
            }) => (session, text),
            _ => panic!("expected claude prompt"),
        };
        assert_eq!(
            prompt(&[
                "okena",
                "claude",
                "prompt",
                "p:0",
                "--session",
                "s1",
                "fix",
                "it"
            ]),
            (
                Some("s1".to_string()),
                vec!["fix".to_string(), "it".to_string()]
            )
        );
        // After the text starts, `--session` is prompt text.
        assert_eq!(
            prompt(&["okena", "claude", "prompt", "p:0", "fix", "--session", "s1"]).0,
            None
        );
        assert!(
            Cli::try_parse_from([
                "okena",
                "claude",
                "start",
                "p:0",
                "--prompt-file",
                "task.md",
                "--trust",
                "--wait"
            ])
            .is_ok()
        );
        // `--wait` waits for the first prompt's turn, so it needs a prompt.
        assert!(Cli::try_parse_from(["okena", "claude", "start", "p:0", "--wait"]).is_err());
        // Everything after `--` belongs to `claude`, flags included.
        let cli = Cli::try_parse_from([
            "okena", "claude", "start", "p:0", "--trust", "--", "--model", "opus", "--json",
        ])
        .unwrap();
        match cli.command {
            Command::Claude {
                cmd:
                    ClaudeCmd::Start {
                        trust,
                        json,
                        claude_args,
                        ..
                    },
            } => {
                assert!(trust);
                assert!(!json, "--json after `--` is claude's, not okena's");
                assert_eq!(claude_args, ["--model", "opus", "--json"]);
            }
            _ => panic!("expected claude start"),
        }
        // Without `--` a stray argument is still an error, not a claude argument.
        assert!(Cli::try_parse_from(["okena", "claude", "start", "p:0", "--model"]).is_err());
        assert!(Cli::try_parse_from(["okena", "claude-remote", "hook", "permission"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "claude-remote", "hook", "event"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "claude-remote", "channel"]).is_ok());
        assert!(Cli::try_parse_from(["okena", "claude-remote", "hook"]).is_err());
        // --user and --project are mutually exclusive.
        assert!(Cli::try_parse_from(["okena", "skill", "install", "--user", "--project"]).is_err());
        // Missing required positional → error.
        assert!(Cli::try_parse_from(["okena", "term", "split", "p/sh"]).is_err());
    }
}
