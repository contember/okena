use crate::keys::SpecialKey;
use crate::shell::ShellType;
use crate::theme::FolderColor;
use crate::types::{DiffMode, ProjectLayoutMode, SplitDirection};
use serde::{Deserialize, Serialize};

pub use crate::usage::{
    ApiExtraUsage, ApiPool, ApiPoolAccount, ApiPoolAccountHistory, ApiPoolAmount, ApiPoolNonstop,
    ApiPoolPace, ApiPoolToday, ApiProviderUsage, ApiResetCredit, ApiResetCredits, ApiUsage,
    ApiUsageCredits, ApiUsagePoint, ApiUsageProvider, ApiUsageStatus, ApiUsageWindow,
    ApiUsageWindowKind, USAGE_HISTORY_MAX_POINTS, UsageRefreshRequest,
};

// ── API request/response types ──────────────────────────────────────────────

/// GET /health response
/// `POST /v1/files/upload`: where the uploaded file was stored on the server
/// host.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApiUploadResponse {
    pub path: String,
}

#[derive(Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
    pub uptime_secs: u64,
}

/// Lightweight system metrics for remote status surfaces.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ApiSystemStats {
    pub cpu_usage: f32,
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
}

/// GET /v1/state response
#[derive(Clone, Serialize, Deserialize)]
pub struct StateResponse {
    pub state_version: u64,
    /// Whether this daemon accepts Start Page creation and launch actions.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub supports_start_page: bool,
    /// Whether this daemon supports running a command in a new tab.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub supports_command_tabs: bool,
    pub projects: Vec<ApiProject>,
    pub focused_project_id: Option<String>,
    pub fullscreen_terminal: Option<ApiFullscreen>,
    #[serde(default)]
    pub project_order: Vec<String>,
    #[serde(default)]
    pub folders: Vec<ApiFolder>,
    #[serde(default)]
    pub windows: Vec<ApiWindow>,
    /// Recent hook execution history (newest first) from the daemon's
    /// `HookMonitor`, so thin clients can render the hook log / status even
    /// though the hooks ran remotely. `#[serde(default)]` keeps snapshots from
    /// older servers (which omit the field) deserializable.
    #[serde(default)]
    pub hooks: Vec<ApiHookExecution>,
    /// Open Claude remote dialogs per terminal id (see
    /// [`crate::claude_remote::ApiClaudeDialog`]); terminals without one are
    /// absent. Runtime-only.
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub claude_dialogs: std::collections::HashMap<String, u32>,
    /// Terminals whose `claude` is connected to Claude remote (hooks or MCP
    /// channel attached), sorted. Runtime-only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub claude_sessions: Vec<String>,
    /// Pull requests of the sessions in `claude_sessions`, newest first, per
    /// terminal id; terminals without one are absent. Runtime-only.
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub claude_pr_links:
        std::collections::HashMap<String, Vec<crate::claude_remote::ApiClaudePrLink>>,
    /// Every terminal in the daemon's registry, sorted: layout panes, panes no
    /// layout lists any more (still addressable by id), service and hook
    /// terminals. Runtime-only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub live_terminal_ids: Vec<String>,
    /// When each terminal last rang the bell or raised an `OSC 9` / `OSC 777`
    /// notification, for terminals that ever did. Lets a client that does not
    /// stream a terminal's output still flag it. Runtime-only; a client tells
    /// new events by a timestamp that moved, never by comparing clocks.
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub terminal_attention: std::collections::HashMap<String, ApiTerminalAttention>,
    /// Attachments by terminal, only when this daemon has auto-resume enabled.
    /// An empty map means no conversations captured. Older peers omit this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_recovery: Option<std::collections::HashMap<String, ApiAgentAttachment>>,
    /// Terminals that were sent Enter, so an agent launched there can have a
    /// conversation to lose. Sent with `agent_recovery`; outlives a desktop
    /// restart. Empty from older peers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub submitted_terminal_ids: Vec<String>,
    /// The daemon's status board: the columns every `ApiProject::status` in
    /// this snapshot refers to. A status id means nothing without the board
    /// of the daemon that set it, so it travels with the projects. `None`
    /// from a daemon older than this field; a client then falls back to its
    /// own columns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_board: Option<ApiStatusBoard>,
}

/// Only the identity needed for the indicator, never a transcript path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiAgentAttachment {
    pub agent: String,
    pub session_id: String,
}

/// A daemon's status board as its settings hold it (`status_board` in its
/// `settings.json`), see [`StateResponse::status_board`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiStatusBoard {
    /// The daemon's own master switch. A desktop viewing this daemon's
    /// projects keeps to its own switch; a client without one (web, mobile)
    /// can follow this.
    #[serde(default)]
    pub enabled: bool,
    /// Ordered columns: `id` is what `ApiProject::status` holds.
    #[serde(default)]
    pub columns: Vec<crate::types::BoardColumn>,
    /// Colour of the "No status" group; `Default` draws it grey.
    #[serde(default)]
    pub no_status_color: FolderColor,
    /// The number of columns before the "No status" group in the board
    /// order, within `0..=columns.len()` (`columns.len()` = last).
    #[serde(default)]
    pub no_status_at: usize,
}

/// Unix-millis timestamps of a terminal's last bell and last desktop
/// notification (see [`StateResponse::terminal_attention`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiTerminalAttention {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bell_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notification_at: Option<u64>,
}

/// OS window bounds in screen pixels.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApiWindowBounds {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// One open OS window onto the shared workspace. Multi-window state is
/// exposed so remote/CLI clients can see what the user actually sees.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApiWindow {
    /// "main" for the main window, or the extra window's UUID string.
    pub id: String,
    /// "main" | "extra"
    pub kind: String,
    /// True if this window currently has OS focus.
    pub active: bool,
    /// Project focused/zoomed in this window's sidebar (per-window focus).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_project_id: Option<String>,
    /// Terminal focused in this window, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_terminal_id: Option<String>,
    /// Fullscreen terminal in this window, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fullscreen: Option<ApiFullscreen>,
    /// Projects visible in this window (after hidden_project_ids + folder_filter), in display order.
    #[serde(default)]
    pub visible_project_ids: Vec<String>,
    /// Active folder filter (folder id) limiting this window's projects, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_filter: Option<String>,
    /// OS window bounds, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<ApiWindowBounds>,
    /// Whether the sidebar is open in this window. None = use app default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_open: Option<bool>,
}

/// PR state from GitHub
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PrState {
    Open,
    Merged,
    Closed,
    Draft,
}

impl PrState {
    /// Display label for this PR state
    pub fn label(&self) -> &'static str {
        match self {
            PrState::Open => "Open",
            PrState::Draft => "Draft",
            PrState::Merged => "Merged",
            PrState::Closed => "Closed",
        }
    }
}

/// Overall CI check rollup status
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CiStatus {
    Success,
    Failure,
    Pending,
}

impl CiStatus {
    pub fn icon(&self) -> &'static str {
        match self {
            CiStatus::Success => "icons/check.svg",
            CiStatus::Failure => "icons/close.svg",
            CiStatus::Pending => "icons/refresh.svg",
        }
    }

    pub fn is_pending(&self) -> bool {
        matches!(self, CiStatus::Pending)
    }
}

/// A single CI check / status entry as returned by `gh pr checks`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiCheck {
    /// Display name (e.g. "Lint", "Test (ubuntu-latest)").
    pub name: String,
    /// Workflow name (e.g. "CI", "Vercel"). `None` for non-Actions checks
    /// where `gh` doesn't expose a workflow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    /// Bucket-derived overall status (pass/fail/pending). Skipped checks
    /// are represented by `Pending` and `is_skipped`.
    pub status: CiStatus,
    /// True for checks whose bucket is `"skipping"` — rendered with a
    /// distinct icon and not counted toward pass/fail in the summary.
    #[serde(default)]
    pub is_skipped: bool,
    /// Direct link to the run/check on GitHub (or provider).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// Human-readable description, when `gh` provides one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Elapsed time in milliseconds. `0` when unknown / still running.
    #[serde(default)]
    pub elapsed_ms: u64,
}

impl CiCheck {
    /// Format `elapsed_ms` as compact "Xs" or "XmYs" (or "—" when 0).
    pub fn elapsed_label(&self) -> String {
        if self.elapsed_ms == 0 {
            return "\u{2014}".to_string();
        }
        let secs = self.elapsed_ms / 1000;
        if secs < 60 {
            format!("{}s", secs)
        } else {
            format!("{}m{}s", secs / 60, secs % 60)
        }
    }
}

/// Summary of CI check results
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiCheckSummary {
    pub status: CiStatus,
    pub passed: usize,
    pub failed: usize,
    pub pending: usize,
    pub total: usize,
    /// Per-check details; empty when `gh pr checks` didn't return rich
    /// info (e.g. on older `gh` versions).
    #[serde(default)]
    pub checks: Vec<CiCheck>,
}

impl CiCheckSummary {
    pub fn tooltip_text(&self) -> String {
        match self.status {
            CiStatus::Success => format!("{}/{} checks passed", self.passed, self.total),
            CiStatus::Failure => format!(
                "{} failed, {} passed of {} checks",
                self.failed, self.passed, self.total
            ),
            CiStatus::Pending => format!(
                "{} pending, {} passed of {} checks",
                self.pending, self.passed, self.total
            ),
        }
    }
}

/// Pull request info
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrInfo {
    pub url: String,
    pub state: PrState,
    pub number: u32,
    /// The PR's base (target) branch, e.g. `main` or `develop`. Used to measure
    /// ahead/behind against what the PR actually diffs against rather than the
    /// repo default. `None` when unknown (older hosts, or `gh` didn't report it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// The PR's entry in the base branch's GitHub merge queue. `None` when the
    /// PR is not queued, or the repository has no merge queue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_queue: Option<MergeQueueEntry>,
}

impl PrInfo {
    /// Hover text for the PR badge while the PR sits in a merge queue, e.g.
    /// `PR #12 · In merge queue · position 3 · ETA ~12 min`.
    pub fn merge_queue_tooltip(&self) -> Option<String> {
        let entry = self.merge_queue.as_ref()?;
        let mut parts = vec![
            format!("PR #{}", self.number),
            "In merge queue".to_string(),
            format!("position {}", entry.position),
        ];
        if let Some(note) = entry.state.note() {
            parts.push(note.to_string());
        }
        if let Some(secs) = entry.estimated_secs {
            parts.push(format!("ETA {}", format_eta(secs)));
        }
        Some(parts.join(" · "))
    }
}

fn format_eta(secs: u64) -> String {
    let minutes = secs.div_ceil(60);
    if minutes < 60 {
        format!("~{minutes} min")
    } else {
        format!("~{} h {} min", minutes / 60, minutes % 60)
    }
}

/// A pull request's place in a GitHub merge queue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeQueueEntry {
    /// Position in the queue as GitHub reports it (1 = next to merge).
    pub position: u32,
    pub state: MergeQueueState,
    /// GitHub's estimate of the time left until the PR merges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_secs: Option<u64>,
}

/// GitHub's `MergeQueueEntryState`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MergeQueueState {
    Queued,
    AwaitingChecks,
    Mergeable,
    Locked,
    Unmergeable,
}

impl MergeQueueState {
    /// Extra tooltip wording; plain `Queued` needs none.
    fn note(self) -> Option<&'static str> {
        match self {
            MergeQueueState::Queued => None,
            MergeQueueState::AwaitingChecks => Some("waiting for checks"),
            MergeQueueState::Mergeable => Some("ready to merge"),
            MergeQueueState::Locked => Some("merging"),
            MergeQueueState::Unmergeable => Some("unmergeable, will be removed from the queue"),
        }
    }
}

/// Open pull request offered as a worktree source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreePullRequest {
    pub number: u32,
    pub title: String,
    pub branch: String,
}

/// Daemon-resolved worktree paths for the worktree management popover.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiWorktreeEntry {
    pub worktree_path: String,
    pub project_path: String,
    pub branch: String,
    pub is_main: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ApiGitStatus {
    pub branch: Option<String>,
    pub lines_added: usize,
    pub lines_removed: usize,
    /// Pull request info for the current branch (if any). Populated on the
    /// host from `gh` and forwarded to remote clients so the status pill shows
    /// the PR badge over a connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_info: Option<PrInfo>,
    /// CI / pipeline status for the current branch's HEAD commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci_checks: Option<CiCheckSummary>,
    /// Commits the local branch is ahead of its upstream (`None` if no upstream).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ahead: Option<usize>,
    /// Commits the local branch is behind its upstream (`None` if no upstream).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behind: Option<usize>,
    /// Commits not yet pushed to `origin/<branch>` (`None` if never pushed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unpushed: Option<usize>,
    /// The base ref (e.g. `origin/main`) this branch is reviewed against,
    /// driving the "Review changes" branch-vs-base diff chip. `None` if not
    /// resolvable. Carried over the wire so daemon-client projects surface the
    /// chip — without it the GUI hard-codes `None` and the chip never renders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_base: Option<String>,
    /// The repository's default branch (e.g. `main`). Used to suppress the
    /// redundant base label on the ahead/behind chip when the review base is
    /// the default branch (the common case). Carried over the wire so the
    /// daemon-client GUI can hide the label too — without it the GUI hard-codes
    /// `None` and the label always shows. `None` when unresolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
}

/// Wire projection of a daemon-originated toast, forwarded to thin clients so
/// the daemon-client GUI can surface notifications that the daemon itself has no
/// surface to show (e.g. lifecycle-hook failures from the daemon's
/// `HookMonitor`).
///
/// Deliberately omits the local-only `Toast` fields: `created: Instant` and
/// `ttl: Duration` are not serde-serializable as-is, so the TTL travels as
/// `ttl_ms` and the client stamps a fresh `created` on receipt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiToast {
    pub id: String,
    /// One of "success" | "error" | "warning" | "info".
    pub level: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Time-to-live in milliseconds.
    pub ttl_ms: u64,
    /// Clickable actions (buttons). Empty for ordinary informational toasts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<ApiToastAction>,
}

/// A clickable button on a wire toast. `id` is opaque (the client decodes it,
/// e.g. `soft_close_undo:<project>:<terminal>`); `style` is one of
/// "default" | "primary" | "danger".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiToastAction {
    pub id: String,
    pub label: String,
    pub style: String,
}

/// One-shot desktop presentation request emitted after an external
/// `FocusTerminal` action succeeds on the daemon. Unlike workspace state, this
/// is intentionally transient: connected desktop clients focus and raise the
/// requested pane once without repeatedly stealing focus on later state syncs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiTerminalFocusRequest {
    pub project_id: String,
    pub terminal_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
}

/// One-shot desktop presentation request emitted after an external
/// `SetProjectShowInOverview` action succeeds on the daemon. Each desktop owns
/// its per-window hidden sets, so it applies the requested state to its own
/// window; the daemon's `show_in_overview` never drives desktop visibility.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiProjectVisibilityRequest {
    pub project_id: String,
    pub show: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
}

/// One-shot desktop presentation request emitted after an external
/// `SetFullscreen` action succeeds on the daemon. `terminal_id: None` exits
/// fullscreen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiFullscreenRequest {
    pub project_id: String,
    pub terminal_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
}

/// One-shot desktop presentation request emitted after an external
/// `CreateWorktree` with an explicit `window` succeeds: the new project shows
/// in that window only and is hidden in every other one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiProjectPlacementRequest {
    pub project_id: String,
    pub window: String,
}

/// One-shot desktop presentation request emitted after an external
/// `SetProjectLayout` action succeeds. Each desktop owns its windows' layout
/// mode, so it applies the mode to its own window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiProjectLayoutRequest {
    pub mode: ProjectLayoutMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
}

/// One-shot desktop presentation request emitted after an external
/// `SetStatusLanes` action succeeds. Lanes are per desktop window, so each
/// desktop applies the request to its own window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiStatusLanesRequest {
    pub project_id: String,
    pub on: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
}

/// One-shot desktop presentation request emitted after an external
/// `SetOverviewStatusLanes` action succeeds. The overview's lanes are per
/// desktop window, so each desktop applies the request to its own window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiOverviewStatusLanesRequest {
    pub on: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
}

/// One-shot request for the desktops on the daemon's host to relaunch into an
/// installed update. The daemon is already restarting when it is sent: each
/// desktop waits for a daemon other than `daemon_pid`, then relaunches itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiAppRestartRequest {
    pub version: String,
    pub daemon_pid: u32,
}

/// A desktop `POST /v1/update/restart` asked to relaunch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiRestartedDesktop {
    /// The daemon's id for the desktop's WebSocket connection.
    pub connection_id: u64,
    /// How many windows the desktop declared.
    pub windows: usize,
}

/// Reply of `POST /v1/update/restart`: the daemon `daemon_pid` is restarting
/// into `version` and asked `desktops` to relaunch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiUpdateRestartResponse {
    pub version: String,
    pub daemon_pid: u32,
    pub desktops: Vec<ApiRestartedDesktop>,
}

/// The terminals a new worktree starts with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeLayout {
    /// The parent project's layout structure, one fresh terminal per slot.
    #[default]
    Parent,
    /// One terminal.
    Single,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ApiProject {
    pub id: String,
    pub name: String,
    pub path: String,
    #[serde(alias = "is_visible")]
    pub show_in_overview: bool,
    pub layout: Option<ApiLayoutNode>,
    pub terminal_names: std::collections::HashMap<String, String>,
    /// User-set status of the project / worktree (a board column id).
    /// Omitted when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Per-terminal agent status (`OSC 9001`) for terminals in this project that
    /// currently have one. Lets remote / mobile clients show the same agent
    /// indicators as the desktop. Runtime-only; omitted when empty.
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub terminal_agent_status: std::collections::HashMap<String, crate::agent_status::AgentStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_status: Option<ApiGitStatus>,
    #[serde(default)]
    pub folder_color: FolderColor,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<ApiServiceInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_info: Option<ApiWorktreeMetadata>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub worktree_ids: Vec<String>,
    /// Whether this project is pinned to the top of the activity-sorted view.
    /// Carried over the wire so daemon-client projects keep their pin marker
    /// and stable pinned-tier ordering.
    #[serde(default)]
    pub pinned: bool,
    /// Unix-millis timestamp of last meaningful activity, driving the
    /// activity-sorted sidebar order. Without it daemon-client projects would
    /// all sort as "no activity".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_at: Option<u64>,
    /// Per-project default shell override (so the shell picker reflects the
    /// current selection for daemon-client projects).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_shell: Option<ShellType>,
    /// Lifecycle-hook terminals shown in the service panel. Projected onto the
    /// wire so daemon-client projects surface their hook terminals (the domain
    /// `HookTerminalEntry` lives in `okena-state` and can't be referenced here
    /// without a dependency cycle — see [`ApiHookTerminalEntry`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hook_terminals: Vec<ApiHookTerminalEntry>,
    /// Per-project lifecycle-hook overrides. Carried so daemon-client clients
    /// can display + edit the real hooks (the daemon, not the client, applies
    /// them on PTY spawn). Empty for projects with no per-project overrides.
    #[serde(default, skip_serializing_if = "ApiHooksConfig::is_empty")]
    pub hooks: ApiHooksConfig,
    /// Whether the worktree backing this project is still being checked out on
    /// disk (optimistic create in flight). Clients render the "Setting up
    /// worktree…" placeholder while true; serde-defaulted so older peers that
    /// omit the field decode as "not creating" (a legitimate bookmark, not a
    /// perpetual placeholder).
    #[serde(default)]
    pub is_creating: bool,
    /// Whether a `before_worktree_remove` hook-gated close is in progress on the
    /// daemon. Clients render the dimmed "Closing…" row while true and heal their
    /// client-local optimistic flag when this arrives false (close aborted).
    /// serde-defaulted so older peers that omit the field decode as "not
    /// closing".
    #[serde(default)]
    pub is_closing: bool,
    /// How far the in-flight clone behind this project has got, e.g.
    /// `Receiving objects: 42%`. Clients show it inside the creating
    /// placeholder. serde-defaulted so older peers that omit it decode as
    /// "creating, but no detail" rather than failing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creating_progress: Option<String>,
}

/// Wire mirror of `okena_state::HookTerminalStatus` (which can't be referenced
/// from `okena-core` without a dependency cycle). Converted via
/// `HookTerminalStatus::{to_api,from_api}` in `okena-state`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ApiHookTerminalStatus {
    Running,
    Succeeded,
    Failed { exit_code: i32 },
}

/// Wire mirror of a hook terminal entry shown in the service panel. The
/// terminal id (the map key in the domain type) is inlined here as `terminal_id`
/// so the wire form is a flat list.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApiHookTerminalEntry {
    pub terminal_id: String,
    pub label: String,
    pub status: ApiHookTerminalStatus,
    pub hook_type: String,
    pub command: String,
    pub cwd: String,
    /// Unix seconds at which the hook finished, `None` while running. Older
    /// daemons omit it; the client only uses it to order eviction candidates.
    #[serde(default)]
    pub finished_at: Option<u64>,
}

/// Wire mirror of `okena_hooks::HookStatus`. Durations are carried as whole
/// milliseconds (the domain `Duration`/`Instant` types don't cross the wire).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ApiHookStatus {
    Running,
    Succeeded {
        duration_ms: u64,
    },
    Failed {
        duration_ms: u64,
        exit_code: i32,
        stderr: String,
    },
    SpawnError {
        message: String,
    },
}

/// Wire mirror of `okena_hooks::HookExecution` — one row in the hook log.
///
/// The domain type keeps `started_at: Instant`, which is process-local and
/// cannot be serialized; the client reconstructs a fresh `Instant` on ingest
/// (only the still-`Running` elapsed readout depends on it, and that
/// self-corrects once the hook finishes and carries a concrete duration).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApiHookExecution {
    pub id: u64,
    pub hook_type: String,
    pub command: String,
    pub project_name: String,
    pub status: ApiHookStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_id: Option<String>,
}

/// Wire mirror of `okena_state::ProjectHooks`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ApiProjectHooks {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_open: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_close: Option<String>,
}

/// Wire mirror of `okena_state::TerminalHooks`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ApiTerminalHooks {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_create: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_close: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_wrapper: Option<String>,
}

/// Wire mirror of `okena_state::WorktreeHooks`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ApiWorktreeHooks {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_create: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_close: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_merge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_merge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_remove: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_remove: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_rebase_conflict: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_dirty_close: Option<String>,
}

/// Wire mirror of `okena_state::HooksConfig` — per-project lifecycle hook
/// overrides. Carried so daemon-client clients show and edit the *real*
/// per-project hooks (the daemon applies them when it spawns PTYs). Converted
/// via `HooksConfig::{to_api,from_api}` in `okena-state`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ApiHooksConfig {
    #[serde(default, skip_serializing_if = "is_default")]
    pub project: ApiProjectHooks,
    #[serde(default, skip_serializing_if = "is_default")]
    pub terminal: ApiTerminalHooks,
    #[serde(default, skip_serializing_if = "is_default")]
    pub worktree: ApiWorktreeHooks,
}

impl ApiHooksConfig {
    pub fn is_empty(&self) -> bool {
        *self == ApiHooksConfig::default()
    }
}

fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApiWorktreeMetadata {
    pub parent_project_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_override: Option<FolderColor>,
    /// Whether the user renamed this worktree (clients then show the stored
    /// name instead of the live branch). serde-defaulted for older peers.
    #[serde(default)]
    pub custom_name: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApiServiceInfo {
    pub name: String,
    pub status: String, // "running", "stopped", "crashed", "starting", "restarting"
    pub terminal_id: Option<String>,
    #[serde(default)]
    pub ports: Vec<u16>,
    /// Exit code when status is "crashed"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<u32>,
    /// Service kind: "okena" or "docker_compose"
    #[serde(default = "default_service_kind")]
    pub kind: String,
    /// Docker service not listed in okena.yaml filter
    #[serde(default)]
    pub is_extra: bool,
}

fn default_service_kind() -> String {
    "okena".to_string()
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ApiFolder {
    pub id: String,
    pub name: String,
    pub project_ids: Vec<String>,
    #[serde(default)]
    pub folder_color: FolderColor,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ApiLayoutNode {
    Terminal {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_page: Option<StartPage>,
        terminal_id: Option<String>,
        minimized: bool,
        detached: bool,
        #[serde(default)]
        shell_type: ShellType,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cols: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rows: Option<u16>,
    },
    Split {
        direction: SplitDirection,
        sizes: Vec<f32>,
        children: Vec<ApiLayoutNode>,
    },
    Tabs {
        children: Vec<ApiLayoutNode>,
        active_tab: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApiFullscreen {
    pub project_id: String,
    pub terminal_id: String,
}

/// The kind of a path resolved on the daemon filesystem.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolvedPathKind {
    File,
    Directory,
}

/// One daemon-native ancestor used by the file browser breadcrumb.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathBreadcrumb {
    pub canonical_path: String,
    pub label: String,
}

/// A path resolved on the daemon that owns the filesystem.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedPath {
    pub canonical_path: String,
    pub name: String,
    pub kind: ResolvedPathKind,
    pub size: u64,
    pub modified_at_millis: Option<u64>,
    /// Set when the path is inside a known project on this daemon.
    pub project_id: Option<String>,
    pub relative_path: Option<String>,
    /// Ordered from the filesystem root through this path.
    pub breadcrumbs: Vec<PathBreadcrumb>,
}

/// Identifies a daemon-side file for streaming downloads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum FileDownloadRequest {
    Project {
        project_id: String,
        relative_path: String,
    },
    Terminal {
        terminal_id: String,
        path: String,
    },
    Path {
        root: String,
        relative_path: String,
    },
}

/// A movable, persistent pane which has not yet created a terminal process.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartPage {
    pub id: String,
    pub cwd: String,
}

/// How long a synchronous (blocking) lifecycle hook may run before it is
/// killed and counted as failed. Clients that wait for an action running such
/// hooks size their timeout from it.
pub const SYNC_HOOK_TIMEOUT_SECS: u64 = 300;

/// POST /v1/actions request body (tagged enum)
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ActionRequest {
    /// Capture a root lifecycle hook without relying on a Unix terminal device.
    ReportAgentSession {
        terminal_id: String,
        agent: String,
        event: serde_json::Value,
    },
    /// Inspect remembered identity without materializing a terminal.
    GetAgentSession {
        terminal_id: String,
    },
    SendText {
        terminal_id: String,
        text: String,
    },
    SendBytes {
        terminal_id: String,
        data: Vec<u8>,
    },
    RunCommand {
        terminal_id: String,
        command: String,
    },
    SendSpecialKey {
        terminal_id: String,
        key: SpecialKey,
    },
    SplitTerminal {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        start_page: bool,
        project_id: String,
        path: Vec<usize>,
        direction: SplitDirection,
    },
    CloseTerminal {
        project_id: String,
        terminal_id: String,
    },
    CloseTerminals {
        project_id: String,
        terminal_ids: Vec<String>,
    },
    /// Undo an in-flight soft-close: restore the terminal to the layout (the
    /// daemon checks whether its PTY is still alive). Terminal-only.
    UndoSoftClose {
        terminal_id: String,
    },
    /// Finalize an in-flight soft-close immediately ("Close now"): kill the
    /// kept-alive PTY without waiting out the grace period. Terminal-only.
    CloseTerminalNow {
        terminal_id: String,
    },
    FocusTerminal {
        project_id: String,
        terminal_id: String,
        /// Target window ("main" or an extra window's UUID). None = the focused window.
        #[serde(default)]
        window: Option<String>,
    },
    /// Record project recency without changing daemon-side focus presentation.
    RecordProjectActivity {
        project_id: String,
    },
    /// The terminal's visible screen as `{"content": <string>}`, or with
    /// `scrollback` its last that many rows of scrollback and screen.
    ReadContent {
        terminal_id: String,
        /// Omitted when `None`: daemons that predate it reject the field.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scrollback: Option<std::num::NonZeroU32>,
    },
    /// Capture a terminal's full scrollback buffer (tmux `capture-pane`). The
    /// daemon writes it to a temp file, reads it back, and returns the content
    /// as `{"content": <string>}`; the client writes its own local copy.
    /// Terminal-only, mirroring `ReadContent`.
    ExportBuffer {
        terminal_id: String,
    },
    Resize {
        terminal_id: String,
        cols: u16,
        rows: u16,
    },
    LaunchStartPage {
        project_id: String,
        /// Absent only for the first terminal on an empty project screen.
        page_id: Option<String>,
        shell: ShellType,
        command: Option<String>,
    },
    CreateTerminal {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        start_page: bool,
        project_id: String,
    },
    UpdateSplitSizes {
        project_id: String,
        path: Vec<usize>,
        sizes: Vec<f32>,
    },
    ToggleMinimized {
        project_id: String,
        terminal_id: String,
    },
    SetFullscreen {
        project_id: String,
        terminal_id: Option<String>,
        /// Target window ("main" or an extra window's UUID). None = the focused window.
        #[serde(default)]
        window: Option<String>,
    },
    /// Set a desktop window's project layout (columns, rows or grid). Pure
    /// desktop presentation: the daemon only validates it and pushes it on.
    SetProjectLayout {
        mode: ProjectLayoutMode,
        /// Target window ("main" or an extra window's UUID). None = the focused window.
        #[serde(default)]
        window: Option<String>,
    },
    RenameTerminal {
        project_id: String,
        terminal_id: String,
        name: String,
    },
    /// Set (`Some(column id)`) or clear (`None`) a project's user status.
    SetProjectStatus {
        project_id: String,
        #[serde(default)]
        status: Option<String>,
    },
    /// Show (`on`) or flatten a project family's status lanes in a desktop
    /// window. A worktree stands for its parent's family. Pure desktop
    /// presentation: the daemon only validates the project and pushes it on.
    SetStatusLanes {
        project_id: String,
        on: bool,
        /// Target window ("main" or an extra window's UUID). None = the focused window.
        #[serde(default)]
        window: Option<String>,
    },
    /// Show (`on`) or flatten the status lanes of a desktop window's overview
    /// (no project focused), which group every visible column by status. Pure
    /// desktop presentation: the daemon only validates it and pushes it on.
    SetOverviewStatusLanes {
        on: bool,
        /// Target window ("main" or an extra window's UUID). None = the focused window.
        #[serde(default)]
        window: Option<String>,
    },
    /// Switch the shell of an existing terminal: the daemon kills the old PTY
    /// and respawns at the same layout path with `shell` (resolving Default →
    /// project default → global default and applying shell-wrapper/on_create
    /// hooks, like any uninitialized terminal).
    SwitchTerminalShell {
        project_id: String,
        terminal_id: String,
        shell: ShellType,
    },
    AddTab {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        start_page: bool,
        project_id: String,
        path: Vec<usize>,
        in_group: bool,
    },
    /// Launch a command in a new tab alongside an existing running pane.
    AddCommandTab {
        project_id: String,
        /// The source terminal whose current directory and tab group are used.
        terminal_id: String,
        shell: ShellType,
        /// The shell command, or an empty string when the pane runs a program directly.
        command: String,
    },
    SetActiveTab {
        project_id: String,
        path: Vec<usize>,
        index: usize,
    },
    MoveTab {
        project_id: String,
        path: Vec<usize>,
        from_index: usize,
        to_index: usize,
    },
    MoveTerminalToTabGroup {
        project_id: String,
        terminal_id: String,
        target_path: Vec<usize>,
        position: Option<usize>,
        #[serde(default)]
        target_project_id: Option<String>,
    },
    MovePaneTo {
        project_id: String,
        terminal_id: String,
        target_project_id: String,
        target_terminal_id: String,
        zone: String,
    },
    GitStatus {
        project_id: String,
    },
    GitDiffSummary {
        project_id: String,
    },
    GitDiff {
        project_id: String,
        #[serde(default)]
        mode: DiffMode,
        #[serde(default)]
        ignore_whitespace: bool,
    },
    /// The changed files of a comparison without their hunks; the hunks of one
    /// file come from `GitFileDiff`.
    GitDiffFiles {
        project_id: String,
        #[serde(default)]
        mode: DiffMode,
        #[serde(default)]
        ignore_whitespace: bool,
    },
    /// One file of a `GitDiffFiles` listing, identified by both of its paths.
    GitFileDiff {
        project_id: String,
        #[serde(default)]
        mode: DiffMode,
        #[serde(default)]
        ignore_whitespace: bool,
        old_path: Option<String>,
        new_path: Option<String>,
    },
    /// What the comparison is made of: every changed file's role, and how much
    /// of the implementation volume is tests written inside implementation files.
    ReviewComposition {
        project_id: String,
        #[serde(default)]
        mode: DiffMode,
        #[serde(default)]
        ignore_whitespace: bool,
    },
    GitBranches {
        project_id: String,
    },
    GitListPullRequests {
        project_id: String,
        #[serde(default = "default_pull_request_limit")]
        limit: usize,
        /// Search text; empty lists the newest open PRs.
        #[serde(default)]
        query: String,
    },
    GitFileContents {
        project_id: String,
        file_path: String,
        #[serde(default)]
        mode: DiffMode,
    },
    GitBinaryFileContents {
        project_id: String,
        old_path: Option<String>,
        new_path: Option<String>,
        #[serde(default)]
        mode: DiffMode,
    },
    GitCommitGraph {
        project_id: String,
        count: usize,
        #[serde(default)]
        branch: Option<String>,
    },
    GitListBranches {
        project_id: String,
    },
    GitListWorktrees {
        project_id: String,
    },
    WorktreeCloseInfo {
        project_id: String,
    },
    GenerateWorktreeBranchName {
        project_id: String,
    },
    GitListBranchesClassified {
        project_id: String,
    },
    GitCheckoutLocalBranch {
        project_id: String,
        branch: String,
    },
    GitCheckoutRemoteBranch {
        project_id: String,
        remote_branch: String,
    },
    GitCreateAndCheckoutBranch {
        project_id: String,
        new_name: String,
        #[serde(default)]
        start_point: Option<String>,
    },
    GitStageFile {
        project_id: String,
        file_path: String,
    },
    GitUnstageFile {
        project_id: String,
        file_path: String,
    },
    GitDiscardFile {
        project_id: String,
        file_path: String,
    },
    GitBlame {
        project_id: String,
        relative_path: String,
    },
    GitFileHistory {
        project_id: String,
        relative_path: String,
        count: usize,
    },
    AddProject {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        start_page: bool,
        name: String,
        path: String,
        /// A `path` in a linked git worktree goes under the project of its
        /// repository's main checkout instead of the top level, labelled by
        /// its branch (`name` is not used then). The reply carries
        /// `parent_project_id` when it did, `not_nested` with the reason when
        /// the path is a linked worktree that stayed top-level.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        nest_worktree: bool,
    },
    /// Clone `url` into `parent_dir`/`directory` and add the checkout as a
    /// project. The parent and the directory name travel separately so the
    /// receiving host joins them with ITS own separator — a remote daemon may
    /// not share the caller's path conventions.
    CloneProject {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        start_page: bool,
        url: String,
        parent_dir: String,
        directory: String,
        name: String,
    },
    ReorderProjectInFolder {
        folder_id: String,
        project_id: String,
        new_index: usize,
    },
    SetProjectColor {
        project_id: String,
        color: FolderColor,
    },
    SetFolderColor {
        folder_id: String,
        color: FolderColor,
    },
    StartService {
        project_id: String,
        service_name: String,
    },
    StopService {
        project_id: String,
        service_name: String,
    },
    RestartService {
        project_id: String,
        service_name: String,
    },
    StartAllServices {
        project_id: String,
    },
    StopAllServices {
        project_id: String,
    },
    ReloadServices {
        project_id: String,
    },
    CreateWorktree {
        project_id: String,
        branch: String,
        #[serde(default)]
        create_branch: bool,
        /// Desktop window the new worktree lands in ("main" or an extra
        /// window's UUID). None = the first window showing the parent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window: Option<String>,
        /// Terminals of the new worktree; None = clone the parent's layout.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layout: Option<WorktreeLayout>,
        /// Name of the worktree's first terminal.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminal_name: Option<String>,
        /// Reply once the checkout exists and its terminals run (with their
        /// ids), or with the error that rolled the worktree back, instead of
        /// optimistically with `pending: true`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        wait: bool,
        /// Open Start Page for an ordinary freshly seeded terminal.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        start_page: bool,
    },
    /// Track an already-on-disk git worktree (discovered by a client-side git
    /// scan) as a project under `parent_project_id`. The daemon creates the
    /// project, links it to the parent, and initializes its first pane.
    AddDiscoveredWorktree {
        parent_project_id: String,
        worktree_path: String,
        branch: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        start_page: bool,
    },
    /// Make a project a worktree of `parent_project_id`, or with `None` a
    /// top-level project again. The project keeps its id, layout and running
    /// terminals; nothing on disk changes.
    SetProjectParent {
        project_id: String,
        parent_project_id: Option<String>,
    },
    /// Rerun a lifecycle-hook terminal. The daemon kills the old PTY, spawns a
    /// fresh shell at the hook's cwd, and re-types the stored command — command
    /// + cwd are read daemon-side from the hook terminal entry.
    RerunHook {
        project_id: String,
        terminal_id: String,
    },
    /// Stop and remove a lifecycle-hook terminal on the daemon.
    DismissHook {
        project_id: String,
        terminal_id: String,
    },
    ListFiles {
        project_id: String,
        #[serde(default)]
        show_ignored: bool,
    },
    ListDirectory {
        project_id: String,
        #[serde(default)]
        relative_path: String,
        #[serde(default)]
        show_ignored: bool,
    },
    ReadFile {
        project_id: String,
        relative_path: String,
    },
    ReadFileBytes {
        project_id: String,
        relative_path: String,
    },
    ResolveProjectPath {
        project_id: String,
        relative_path: String,
    },
    ResolveTerminalPath {
        terminal_id: String,
        path: String,
    },
    ResolvePath {
        path: String,
    },
    ResolvePathInScope {
        root: String,
        relative_path: String,
    },
    ListPathFiles {
        root: String,
        #[serde(default)]
        show_ignored: bool,
    },
    ListPathDirectory {
        root: String,
        #[serde(default)]
        relative_path: String,
        #[serde(default)]
        show_ignored: bool,
    },
    ReadPathFile {
        root: String,
        relative_path: String,
    },
    ReadPathFileBytes {
        root: String,
        relative_path: String,
    },
    PathFileSize {
        root: String,
        relative_path: String,
    },
    SearchPathContent {
        root: String,
        query: String,
        #[serde(default)]
        case_sensitive: bool,
        #[serde(default = "default_search_mode")]
        mode: String,
        #[serde(default = "default_max_results")]
        max_results: usize,
        #[serde(default)]
        file_glob: Option<String>,
        #[serde(default)]
        context_lines: usize,
        #[serde(default)]
        show_ignored: bool,
    },
    RenamePath {
        root: String,
        relative_path: String,
        new_name: String,
    },
    DeletePath {
        root: String,
        relative_path: String,
    },
    ReadTerminalFile {
        terminal_id: String,
        path: String,
    },
    ReadTerminalFileBytes {
        terminal_id: String,
        path: String,
    },
    TerminalFileSize {
        terminal_id: String,
        path: String,
    },
    FileSize {
        project_id: String,
        relative_path: String,
    },
    SearchContent {
        project_id: String,
        query: String,
        #[serde(default)]
        case_sensitive: bool,
        #[serde(default = "default_search_mode")]
        mode: String,
        #[serde(default = "default_max_results")]
        max_results: usize,
        #[serde(default)]
        file_glob: Option<String>,
        #[serde(default)]
        context_lines: usize,
        #[serde(default)]
        show_ignored: bool,
    },
    RenameFile {
        project_id: String,
        relative_path: String,
        new_name: String,
    },
    DeleteFile {
        project_id: String,
        relative_path: String,
    },
    CreateFile {
        project_id: String,
        relative_path: String,
    },
    CreateDirectory {
        project_id: String,
        relative_path: String,
    },
    RenameProject {
        project_id: String,
        name: String,
    },
    /// Replace a project's per-project lifecycle-hook overrides. Sent by a
    /// client whose settings panel edited them; the daemon owns the
    /// authoritative `ProjectData.hooks` and applies them on PTY spawn.
    UpdateProjectHooks {
        project_id: String,
        // Boxed: this is by far the largest `ActionRequest` variant, and an
        // unboxed `ApiHooksConfig` here trips `clippy::large_enum_variant`.
        hooks: Box<ApiHooksConfig>,
    },
    RenameProjectDirectory {
        project_id: String,
        new_name: String,
    },
    /// Repoint a project at a directory that already exists on disk, without
    /// moving anything. Unlike `RenameProjectDirectory` — which renames the
    /// folder in place and therefore requires the target *not* to exist — this
    /// adopts an existing directory, for when the folder was moved outside
    /// okena and the recorded path went stale.
    ChangeProjectPath {
        project_id: String,
        new_path: String,
    },
    DeleteProject {
        project_id: String,
    },
    SetProjectShowInOverview {
        project_id: String,
        show: bool,
        /// Target window ("main" or an extra window's UUID). None = the focused window.
        #[serde(default)]
        window: Option<String>,
    },
    RemoveWorktreeProject {
        project_id: String,
        #[serde(default)]
        force: bool,
    },
    /// Delete a worktree checkout Git no longer tracks, and drop its project.
    ///
    /// The fallback for a checkout whose metadata entry was pruned: Git refuses
    /// to remove it, so `RemoveWorktreeProject` and `CloseWorktree` can never
    /// succeed and the row would otherwise be stuck forever. Deletes the
    /// directory with no dirty-state check — send it only on explicit user
    /// confirmation, and only after the standard close has already failed.
    ForceRemoveWorktreeProject {
        project_id: String,
        /// Delete the checkout even when its `before_worktree_remove` hook fails.
        /// Set it only on a second confirmation, given after a removal was
        /// refused with [`BEFORE_REMOVE_HOOK_FAILED`]. Omitted when unset:
        /// daemons that predate it reject the field.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        ignore_failed_hook: bool,
    },
    CloseWorktree {
        project_id: String,
        #[serde(default)]
        merge: bool,
        #[serde(default)]
        stash: bool,
        #[serde(default)]
        fetch: bool,
        #[serde(default)]
        push: bool,
        #[serde(default)]
        delete_branch: bool,
    },
    CreateFolder {
        name: String,
    },
    DeleteFolder {
        folder_id: String,
    },
    RenameFolder {
        folder_id: String,
        name: String,
    },
    MoveProjectToFolder {
        project_id: String,
        folder_id: String,
        #[serde(default)]
        position: Option<usize>,
    },
    MoveProjectOutOfFolder {
        project_id: String,
        top_level_index: usize,
    },
    /// Reorder a top-level item (project or folder id) within `project_order`.
    /// Backs the sidebar drag of a project/folder onto a top-level slot.
    MoveProject {
        project_id: String,
        new_index: usize,
    },
    /// Reorder an existing top-level item (folder or already-top-level project)
    /// within `project_order` by its id.
    MoveItemInOrder {
        item_id: String,
        new_index: usize,
    },
    /// Toggle a project's pinned flag.
    ToggleProjectPinned {
        project_id: String,
    },
    /// Reorder a worktree within its parent project's `worktree_ids`.
    ReorderWorktree {
        parent_id: String,
        worktree_id: String,
        new_index: usize,
    },
    /// Set or clear a worktree project's color override.
    SetWorktreeColorOverride {
        project_id: String,
        #[serde(default)]
        color: Option<FolderColor>,
    },

    // ── Sessions (workspace-global; the daemon owns session files + state) ──
    /// List saved sessions from the daemon's profile directory.
    ListSessions,
    /// Load a saved session by name: the daemon reads its own session file
    /// (local ids), kills all terminals, replaces its workspace, and respawns.
    LoadSession {
        name: String,
    },
    /// Save the daemon's current workspace as a named session file.
    SaveSession {
        name: String,
    },
    /// Rename a saved session in the daemon's profile directory.
    RenameSession {
        old_name: String,
        new_name: String,
    },
    /// Delete a saved session from the daemon's profile directory.
    DeleteSession {
        name: String,
    },
    /// Import a workspace file from `path` and switch to it (like LoadSession).
    ImportWorkspace {
        path: String,
    },
    /// Export the daemon's current workspace to a file at `path`.
    ExportWorkspace {
        path: String,
    },

    // ── Settings (app-scoped; handled at the remote bridge) ───────────
    /// Return the full current settings as JSON.
    GetSettings,
    /// Return a defaults instance of the settings (de-facto schema: every key
    /// present with its default value).
    GetSettingsSchema,
    /// Deep-merge `patch` into the current settings and apply.
    SetSettings {
        patch: serde_json::Value,
    },

    // ── Theme (app-scoped; handled at the remote bridge) ──────────────
    /// List built-in + custom themes, flagging the active one.
    GetThemes,
    /// Return a theme as an editable custom-theme blob (the active theme when
    /// `id` is None).
    GetTheme {
        #[serde(default)]
        id: Option<String>,
    },
    /// Activate a theme by id: a built-in mode (auto / dark / light /
    /// pastel-dark / high-contrast) or a custom theme id (with or without the
    /// `custom:` prefix).
    SetTheme {
        id: String,
    },
    /// Report the local desktop's system appearance for Auto terminal colors.
    /// Transient: does not change the persisted theme preference.
    SetSystemAppearance {
        is_dark: bool,
    },
    /// Write a custom theme JSON file (a full `CustomThemeConfig`) and,
    /// when `activate`, switch to it.
    SaveCustomTheme {
        id: String,
        config: serde_json::Value,
        #[serde(default)]
        activate: bool,
    },

    // ── Command palette (app-scoped; handled at the remote bridge) ────
    /// List invokable GUI commands (name, description, category).
    ListActions,
    /// Invoke a named GUI command in a window (the focused window when
    /// `window` is None).
    InvokeAction {
        action_name: String,
        #[serde(default)]
        window: Option<String>,
    },

    // ── Processes (app-scoped; handled at the remote bridge) ──────────
    /// Run one orphaned-process sweep now: processes whose deleted working
    /// directory lay under a development root. `dry_run` (the default) only
    /// lists them. Replies with `{dry_run, dev_roots, candidates, killed}`.
    SweepProcesses {
        #[serde(default = "default_sweep_dry_run")]
        dry_run: bool,
    },

    // ── AI proxy (app-scoped; handled at the remote bridge) ───────────
    /// Manage the host's AI proxy account pool. Replies with
    /// [`crate::ai_proxy::AiProxyState`].
    AiProxy {
        request: crate::ai_proxy::AiProxyCommand,
    },
}

fn default_sweep_dry_run() -> bool {
    true
}

impl ActionRequest {
    /// Carry the creating desktop client's preference to the owning daemon.
    /// Other clients and explicit command launches keep their existing intent.
    pub fn set_show_start_page(&mut self, enabled: bool) {
        match self {
            Self::CreateTerminal { start_page, .. }
            | Self::SplitTerminal { start_page, .. }
            | Self::AddTab { start_page, .. }
            | Self::AddProject { start_page, .. }
            | Self::CloneProject { start_page, .. }
            | Self::CreateWorktree { start_page, .. }
            | Self::AddDiscoveredWorktree { start_page, .. } => *start_page = enabled,
            _ => {}
        }
    }
}

/// Part of every error for a terminal teardown that could not confirm its
/// processes stopped. The tree usually exits a little later, so the request is
/// worth retrying; the CLI exits with [`EXIT_RETRYABLE`] on it.
pub const TEARDOWN_UNVERIFIED: &str = "could not be verified as stopped";

/// Part of the error for a worktree removal its `before_worktree_remove` hook
/// refused (non-zero exit or timeout). Nothing was removed.
pub const BEFORE_REMOVE_HOOK_FAILED: &str = "before_worktree_remove hook failed";

/// CLI exit code for a failure worth retrying (`EX_TEMPFAIL`).
pub const EXIT_RETRYABLE: i32 = 75;

/// Result of processing a remote command on the GPUI thread.
///
/// Lives in `okena-core` (rather than the server crate) so the binary's
/// action-execution layer can produce it without depending on
/// `okena-remote-server`. The server re-exports it as
/// `okena_remote_server::bridge::CommandResult`.
#[derive(Debug)]
pub enum CommandResult {
    /// Success with optional JSON-serializable payload.
    Ok(Option<serde_json::Value>),
    /// Success with raw bytes (e.g., terminal snapshots).
    OkBytes(Vec<u8>),
    /// Terminal snapshot plus the last PTY event incorporated into its grid.
    OkSnapshot { data: Vec<u8>, sequence: u64 },
    /// Error with a human-readable message.
    Err(String),
}

impl ActionRequest {
    /// The window an action explicitly targets ("main" or an extra UUID), if
    /// any. Only the per-window actions carry this; everything else returns
    /// None and lands on the focused window.
    pub fn target_window(&self) -> Option<&str> {
        match self {
            ActionRequest::FocusTerminal { window, .. }
            | ActionRequest::SetProjectShowInOverview { window, .. }
            | ActionRequest::SetFullscreen { window, .. }
            | ActionRequest::SetProjectLayout { window, .. }
            | ActionRequest::SetStatusLanes { window, .. }
            | ActionRequest::SetOverviewStatusLanes { window, .. } => window.as_deref(),
            _ => None,
        }
    }
}

fn default_search_mode() -> String {
    "literal".to_string()
}
fn default_max_results() -> usize {
    1000
}

fn default_pull_request_limit() -> usize {
    20
}

/// POST /v1/pair request
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairRequest {
    pub code: String,
}

/// POST /v1/pair response
#[derive(Serialize, Deserialize)]
pub struct PairResponse {
    pub token: String,
    pub expires_in: u64,
}

/// Generic error response
#[derive(Serialize, Deserialize)]
pub struct ErrorResponse {
    pub error: String,
}

// ── Helper methods ──────────────────────────────────────────────────────────

impl ApiLayoutNode {
    /// Collect all terminal IDs from the layout tree
    pub fn collect_terminal_ids(&self) -> Vec<String> {
        let mut ids = Vec::new();
        self.collect_terminal_ids_into(&mut ids);
        ids
    }

    fn collect_terminal_ids_into(&self, ids: &mut Vec<String>) {
        match self {
            ApiLayoutNode::Terminal { terminal_id, .. } => {
                if let Some(id) = terminal_id {
                    ids.push(id.clone());
                }
            }
            ApiLayoutNode::Split { children, .. } | ApiLayoutNode::Tabs { children, .. } => {
                for child in children {
                    child.collect_terminal_ids_into(ids);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_project_without_nesting_keeps_the_old_wire_form() {
        let old: ActionRequest = serde_json::from_value(serde_json::json!({
            "action": "add_project",
            "name": "p",
            "path": "/p",
        }))
        .expect("old request parses");
        assert!(matches!(
            old,
            ActionRequest::AddProject {
                nest_worktree: false,
                ..
            }
        ));
        assert_eq!(
            serde_json::to_value(&old).unwrap(),
            serde_json::json!({"action": "add_project", "name": "p", "path": "/p"})
        );
    }

    #[test]
    fn create_worktree_without_the_new_fields_keeps_the_old_wire_form() {
        let old: ActionRequest = serde_json::from_value(serde_json::json!({
            "action": "create_worktree",
            "project_id": "p1",
            "branch": "feature",
        }))
        .expect("old request parses");
        let ActionRequest::CreateWorktree {
            layout,
            terminal_name,
            wait,
            start_page,
            ..
        } = &old
        else {
            panic!("expected CreateWorktree");
        };
        assert_eq!(
            (layout, terminal_name, wait, start_page),
            (&None, &None, &false, &false)
        );
        let value = serde_json::to_value(&old).expect("encodes");
        assert!(value.get("wait").is_none() && value.get("layout").is_none());
        assert!(value.get("start_page").is_none());

        let new: ActionRequest = serde_json::from_value(serde_json::json!({
            "action": "create_worktree",
            "project_id": "p1",
            "branch": "feature",
            "layout": "single",
            "terminal_name": "agent",
            "wait": true,
            "start_page": true,
        }))
        .expect("new request parses");
        assert!(matches!(
            new,
            ActionRequest::CreateWorktree {
                layout: Some(WorktreeLayout::Single),
                wait: true,
                start_page: true,
                ..
            }
        ));
    }

    #[test]
    fn set_project_status_action_tolerates_a_missing_status() {
        // An old client that sends no `status` clears, like an explicit null.
        let json = r#"{"action":"set_project_status","project_id":"p1"}"#;
        let parsed: ActionRequest = serde_json::from_str(json).unwrap();
        assert!(matches!(
            parsed,
            ActionRequest::SetProjectStatus { ref project_id, status: None } if project_id == "p1"
        ));
        let json = r#"{"action":"set_project_status","project_id":"p1","status":"review"}"#;
        let parsed: ActionRequest = serde_json::from_str(json).unwrap();
        assert!(matches!(
            parsed,
            ActionRequest::SetProjectStatus { status: Some(ref s), .. } if s == "review"
        ));
    }

    #[test]
    fn state_response_round_trip() {
        let resp = StateResponse {
            state_version: 42,
            supports_start_page: false,
            supports_command_tabs: false,
            projects: vec![ApiProject {
                id: "p1".into(),
                name: "Test".into(),
                path: "/tmp".into(),
                show_in_overview: true,
                layout: Some(ApiLayoutNode::Split {
                    direction: SplitDirection::Horizontal,
                    sizes: vec![50.0, 50.0],
                    children: vec![
                        ApiLayoutNode::Terminal {
                            start_page: None,
                            terminal_id: Some("t1".into()),
                            minimized: false,
                            detached: false,
                            shell_type: ShellType::Default,
                            cols: None,
                            rows: None,
                        },
                        ApiLayoutNode::Tabs {
                            active_tab: 0,
                            children: vec![ApiLayoutNode::Terminal {
                                start_page: None,
                                terminal_id: Some("t2".into()),
                                minimized: true,
                                detached: true,
                                shell_type: ShellType::Default,
                                cols: None,
                                rows: None,
                            }],
                        },
                    ],
                }),
                terminal_names: [("t1".into(), "bash".into())].into_iter().collect(),
                status: None,
                terminal_agent_status: [(
                    "t1".to_string(),
                    crate::agent_status::AgentStatus {
                        lifecycle: crate::agent_status::AgentLifecycle::Working,
                        custom: Some("running tests 3/5".into()),
                        labels: [("stage".to_string(), "verify".to_string())]
                            .into_iter()
                            .collect(),
                    },
                )]
                .into_iter()
                .collect(),
                git_status: None,
                folder_color: FolderColor::Blue,
                services: vec![],
                worktree_info: None,
                worktree_ids: vec![],
                pinned: true,
                last_activity_at: Some(1_700_000_000_000),
                default_shell: Some(ShellType::Default),
                hook_terminals: vec![ApiHookTerminalEntry {
                    terminal_id: "h1".into(),
                    label: "on_project_open".into(),
                    status: ApiHookTerminalStatus::Failed { exit_code: 2 },
                    hook_type: "on_project_open".into(),
                    command: "echo hi".into(),
                    cwd: "/tmp".into(),
                    finished_at: None,
                }],
                hooks: ApiHooksConfig {
                    project: ApiProjectHooks {
                        on_open: Some("echo open".into()),
                        on_close: None,
                    },
                    terminal: ApiTerminalHooks {
                        shell_wrapper: Some("devcontainer exec -- {shell}".into()),
                        ..Default::default()
                    },
                    worktree: ApiWorktreeHooks::default(),
                },
                is_creating: false,
                is_closing: false,
                creating_progress: None,
            }],
            focused_project_id: Some("p1".into()),
            fullscreen_terminal: None,
            project_order: vec!["folder1".into(), "p1".into()],
            folders: vec![ApiFolder {
                id: "folder1".into(),
                name: "My Folder".into(),
                project_ids: vec!["p2".into()],
                folder_color: FolderColor::Red,
            }],
            windows: vec![ApiWindow {
                id: "main".into(),
                kind: "main".into(),
                active: true,
                focused_project_id: Some("p1".into()),
                focused_terminal_id: Some("t1".into()),
                fullscreen: Some(ApiFullscreen {
                    project_id: "p1".into(),
                    terminal_id: "t1".into(),
                }),
                visible_project_ids: vec!["p1".into(), "p2".into()],
                folder_filter: Some("folder1".into()),
                bounds: Some(ApiWindowBounds {
                    x: 10.0,
                    y: 20.0,
                    width: 800.0,
                    height: 600.0,
                }),
                sidebar_open: Some(true),
            }],
            hooks: Vec::new(),
            claude_dialogs: Default::default(),
            claude_sessions: Vec::new(),
            claude_pr_links: Default::default(),
            live_terminal_ids: Vec::new(),
            terminal_attention: Default::default(),
            agent_recovery: None,
            submitted_terminal_ids: Vec::new(),
            status_board: None,
        };
        let json = serde_json::to_string(&resp).unwrap();
        let parsed: StateResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.state_version, 42);
        assert_eq!(parsed.projects.len(), 1);
        assert_eq!(parsed.projects[0].id, "p1");
        assert!(matches!(parsed.projects[0].folder_color, FolderColor::Blue));
        assert!(parsed.projects[0].pinned);
        assert_eq!(parsed.projects[0].last_activity_at, Some(1_700_000_000_000));
        assert_eq!(parsed.projects[0].default_shell, Some(ShellType::Default));
        assert_eq!(parsed.projects[0].hook_terminals.len(), 1);
        assert_eq!(parsed.projects[0].hook_terminals[0].terminal_id, "h1");
        assert!(matches!(
            parsed.projects[0].hook_terminals[0].status,
            ApiHookTerminalStatus::Failed { exit_code: 2 }
        ));
        assert_eq!(
            parsed.projects[0].hooks.project.on_open.as_deref(),
            Some("echo open")
        );
        assert_eq!(parsed.projects[0].hooks.project.on_close, None);
        assert_eq!(
            parsed.projects[0].hooks.terminal.shell_wrapper.as_deref(),
            Some("devcontainer exec -- {shell}")
        );
        assert_eq!(
            parsed.projects[0].hooks.worktree,
            ApiWorktreeHooks::default()
        );
        assert!(parsed.fullscreen_terminal.is_none());
        assert_eq!(parsed.project_order, vec!["folder1", "p1"]);
        assert_eq!(parsed.folders.len(), 1);
        assert_eq!(parsed.folders[0].id, "folder1");
        assert!(matches!(parsed.folders[0].folder_color, FolderColor::Red));
        assert_eq!(parsed.windows.len(), 1);
        let win = &parsed.windows[0];
        assert_eq!(win.id, "main");
        assert_eq!(win.kind, "main");
        assert!(win.active);
        assert_eq!(win.focused_project_id.as_deref(), Some("p1"));
        assert_eq!(win.focused_terminal_id.as_deref(), Some("t1"));
        assert_eq!(win.fullscreen.as_ref().unwrap().terminal_id, "t1");
        assert_eq!(win.visible_project_ids, vec!["p1", "p2"]);
        assert_eq!(win.folder_filter.as_deref(), Some("folder1"));
        assert_eq!(
            win.bounds,
            Some(ApiWindowBounds {
                x: 10.0,
                y: 20.0,
                width: 800.0,
                height: 600.0,
            })
        );
        assert_eq!(win.sidebar_open, Some(true));
    }

    #[test]
    fn state_response_backward_compat() {
        // Old server response without project_order/folders/folder_color
        let json = r#"{"state_version":1,"projects":[{"id":"p1","name":"Test","path":"/tmp","is_visible":true,"layout":null,"terminal_names":{}}],"focused_project_id":null,"fullscreen_terminal":null}"#;
        let parsed: StateResponse = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.project_order.len(), 0);
        assert_eq!(parsed.folders.len(), 0);
        assert!(parsed.windows.is_empty());
        assert!(matches!(
            parsed.projects[0].folder_color,
            FolderColor::Default
        ));
        // A daemon from before the board travelled sends none.
        assert!(parsed.status_board.is_none());
    }

    #[test]
    fn status_board_round_trips_and_is_omitted_when_absent() {
        let state: StateResponse = serde_json::from_value(serde_json::json!({
            "state_version": 1,
            "projects": [],
            "focused_project_id": null,
            "fullscreen_terminal": null,
            "status_board": {
                "enabled": true,
                "columns": [{"id": "x1", "name": "QA", "color": "red"}],
                "no_status_color": "blue",
                "no_status_at": 0,
            },
        }))
        .unwrap();
        let board = state.status_board.clone().unwrap();
        assert!(board.enabled);
        assert_eq!(board.columns[0].id, "x1");
        assert_eq!(board.columns[0].color, FolderColor::Red);
        assert_eq!(board.no_status_color, FolderColor::Blue);
        assert_eq!(board.no_status_at, 0);

        let without = StateResponse {
            status_board: None,
            ..state
        };
        let json = serde_json::to_value(&without).unwrap();
        assert!(json.get("status_board").is_none());
    }

    #[test]
    fn claude_pr_links_are_keyed_by_terminal_and_omitted_when_empty() {
        let state: StateResponse = serde_json::from_value(serde_json::json!({
            "state_version": 1,
            "projects": [],
            "focused_project_id": null,
            "fullscreen_terminal": null,
            "claude_sessions": ["t1"],
            "claude_pr_links": {"t1": [{
                "number": 7,
                "url": "https://github.com/acme/widgets/pull/7",
                "repository": "acme/widgets",
                "last_seen_at": "2026-01-01T10:00:00Z",
            }]},
        }))
        .unwrap();
        assert_eq!(state.claude_pr_links["t1"][0].number, 7);
        assert!(!state.supports_start_page);
        assert!(!state.supports_command_tabs);

        let empty = StateResponse {
            claude_pr_links: Default::default(),
            live_terminal_ids: Vec::new(),
            ..state
        };
        let json = serde_json::to_value(&empty).unwrap();
        assert!(json.get("claude_pr_links").is_none());
        assert!(json.get("supports_command_tabs").is_none());
    }

    #[test]
    fn api_git_status_round_trips_pr_and_ci() {
        let status = ApiGitStatus {
            branch: Some("feature/x".into()),
            lines_added: 12,
            lines_removed: 4,
            pr_info: Some(PrInfo {
                url: "https://github.com/o/r/pull/7".into(),
                state: PrState::Open,
                number: 7,
                base: Some("main".into()),
                merge_queue: Some(MergeQueueEntry {
                    position: 2,
                    state: MergeQueueState::AwaitingChecks,
                    estimated_secs: Some(600),
                }),
            }),
            ci_checks: Some(CiCheckSummary {
                status: CiStatus::Failure,
                passed: 2,
                failed: 1,
                pending: 0,
                total: 3,
                checks: vec![CiCheck {
                    name: "Lint".into(),
                    workflow: Some("CI".into()),
                    status: CiStatus::Failure,
                    is_skipped: false,
                    link: Some("https://github.com/o/r/runs/1".into()),
                    description: None,
                    elapsed_ms: 65_000,
                }],
            }),
            ahead: Some(3),
            behind: Some(1),
            unpushed: Some(2),
            review_base: Some("origin/main".into()),
            default_branch: Some("main".into()),
        };
        let json = serde_json::to_string(&status).unwrap();
        let parsed: ApiGitStatus = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.pr_info, status.pr_info);
        assert_eq!(parsed.ci_checks, status.ci_checks);
        assert_eq!(parsed.ahead, Some(3));
        assert_eq!(parsed.behind, Some(1));
        assert_eq!(parsed.review_base.as_deref(), Some("origin/main"));
        assert_eq!(parsed.default_branch.as_deref(), Some("main"));
        assert_eq!(parsed.unpushed, Some(2));
        assert_eq!(
            parsed.ci_checks.as_ref().unwrap().checks[0].elapsed_label(),
            "1m5s"
        );
    }

    #[test]
    fn merge_queue_tooltip_text() {
        let mut pr = PrInfo {
            url: "https://github.com/o/r/pull/7".into(),
            state: PrState::Open,
            number: 7,
            base: None,
            merge_queue: None,
        };
        assert_eq!(pr.merge_queue_tooltip(), None);

        pr.merge_queue = Some(MergeQueueEntry {
            position: 3,
            state: MergeQueueState::Queued,
            estimated_secs: Some(690),
        });
        assert_eq!(
            pr.merge_queue_tooltip().as_deref(),
            Some("PR #7 · In merge queue · position 3 · ETA ~12 min")
        );

        pr.merge_queue = Some(MergeQueueEntry {
            position: 1,
            state: MergeQueueState::Unmergeable,
            estimated_secs: Some(3_900),
        });
        assert_eq!(
            pr.merge_queue_tooltip().as_deref(),
            Some(
                "PR #7 · In merge queue · position 1 · unmergeable, will be removed from the queue · ETA ~1 h 5 min"
            )
        );
    }

    #[test]
    fn api_git_status_backward_compat_minimal() {
        // An old host sends only branch + line counts; new optional fields
        // must default to None rather than failing to parse.
        let json = r#"{"branch":"main","lines_added":1,"lines_removed":0}"#;
        let parsed: ApiGitStatus = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.branch.as_deref(), Some("main"));
        assert!(parsed.pr_info.is_none());
        assert!(parsed.ci_checks.is_none());
        assert!(parsed.ahead.is_none());
    }

    #[test]
    fn action_request_round_trip() {
        let actions = vec![
            ActionRequest::SendText {
                terminal_id: "t1".into(),
                text: "hello".into(),
            },
            ActionRequest::SendBytes {
                terminal_id: "t1".into(),
                data: vec![0x1b, 0xff],
            },
            ActionRequest::RunCommand {
                terminal_id: "t1".into(),
                command: "ls".into(),
            },
            ActionRequest::SendSpecialKey {
                terminal_id: "t1".into(),
                key: SpecialKey::Enter,
            },
            ActionRequest::SplitTerminal {
                start_page: false,
                project_id: "p1".into(),
                path: vec![0, 1],
                direction: SplitDirection::Vertical,
            },
            ActionRequest::CloseTerminal {
                project_id: "p1".into(),
                terminal_id: "t1".into(),
            },
            ActionRequest::CloseTerminals {
                project_id: "p1".into(),
                terminal_ids: vec!["t1".into(), "t2".into()],
            },
            ActionRequest::FocusTerminal {
                project_id: "p1".into(),
                terminal_id: "t1".into(),
                window: Some("main".into()),
            },
            ActionRequest::RecordProjectActivity {
                project_id: "p1".into(),
            },
            ActionRequest::ReadContent {
                terminal_id: "t1".into(),
                scrollback: std::num::NonZeroU32::new(200),
            },
            ActionRequest::Resize {
                terminal_id: "t1".into(),
                cols: 80,
                rows: 24,
            },
            ActionRequest::CreateTerminal {
                start_page: false,
                project_id: "p1".into(),
            },
            ActionRequest::UpdateSplitSizes {
                project_id: "p1".into(),
                path: vec![0],
                sizes: vec![60.0, 40.0],
            },
            ActionRequest::ToggleMinimized {
                project_id: "p1".into(),
                terminal_id: "t1".into(),
            },
            ActionRequest::SetFullscreen {
                project_id: "p1".into(),
                terminal_id: Some("t1".into()),
                window: Some("main".into()),
            },
            ActionRequest::SetFullscreen {
                project_id: "p1".into(),
                terminal_id: None,
                window: None,
            },
            ActionRequest::RenameTerminal {
                project_id: "p1".into(),
                terminal_id: "t1".into(),
                name: "my-term".into(),
            },
            ActionRequest::SwitchTerminalShell {
                project_id: "p1".into(),
                terminal_id: "t1".into(),
                shell: ShellType::Default,
            },
            ActionRequest::AddTab {
                start_page: false,
                project_id: "p1".into(),
                path: vec![0, 1],
                in_group: true,
            },
            ActionRequest::AddCommandTab {
                project_id: "p1".into(),
                terminal_id: "t1".into(),
                shell: ShellType::Default,
                command: "echo hello".into(),
            },
            ActionRequest::SetActiveTab {
                project_id: "p1".into(),
                path: vec![0],
                index: 2,
            },
            ActionRequest::MoveTab {
                project_id: "p1".into(),
                path: vec![0],
                from_index: 0,
                to_index: 2,
            },
            ActionRequest::MoveTerminalToTabGroup {
                project_id: "p1".into(),
                terminal_id: "t1".into(),
                target_path: vec![1],
                position: Some(0),
                target_project_id: Some("p2".into()),
            },
            ActionRequest::MovePaneTo {
                project_id: "p1".into(),
                terminal_id: "t1".into(),
                target_project_id: "p1".into(),
                target_terminal_id: "t2".into(),
                zone: "left".into(),
            },
            ActionRequest::GitStatus {
                project_id: "p1".into(),
            },
            ActionRequest::GitDiffSummary {
                project_id: "p1".into(),
            },
            ActionRequest::GitDiff {
                project_id: "p1".into(),
                mode: DiffMode::WorkingTree,
                ignore_whitespace: false,
            },
            ActionRequest::GitDiffFiles {
                project_id: "p1".into(),
                mode: DiffMode::Staged,
                ignore_whitespace: true,
            },
            ActionRequest::GitFileDiff {
                project_id: "p1".into(),
                mode: DiffMode::WorkingTree,
                ignore_whitespace: false,
                old_path: Some("src/old.rs".into()),
                new_path: Some("src/new.rs".into()),
            },
            ActionRequest::GitBranches {
                project_id: "p1".into(),
            },
            ActionRequest::GitListPullRequests {
                project_id: "p1".into(),
                limit: 20,
                query: "#42".into(),
            },
            ActionRequest::GitFileContents {
                project_id: "p1".into(),
                file_path: "src/main.rs".into(),
                mode: DiffMode::Staged,
            },
            ActionRequest::GitBinaryFileContents {
                project_id: "p1".into(),
                old_path: Some("old.png".into()),
                new_path: Some("new.png".into()),
                mode: DiffMode::Staged,
            },
            ActionRequest::GitStageFile {
                project_id: "p1".into(),
                file_path: "src/main.rs".into(),
            },
            ActionRequest::GitUnstageFile {
                project_id: "p1".into(),
                file_path: "src/main.rs".into(),
            },
            ActionRequest::GitDiscardFile {
                project_id: "p1".into(),
                file_path: "src/main.rs".into(),
            },
            ActionRequest::GitBlame {
                project_id: "p1".into(),
                relative_path: "src/main.rs".into(),
            },
            ActionRequest::GitFileHistory {
                project_id: "p1".into(),
                relative_path: "src/main.rs".into(),
                count: 100,
            },
            ActionRequest::AddProject {
                start_page: false,
                name: "My Project".into(),
                path: "/home/user/projects/my-project".into(),
                nest_worktree: false,
            },
            ActionRequest::AddProject {
                start_page: false,
                name: "My Project".into(),
                path: "/home/user/projects/my-project-wt".into(),
                nest_worktree: true,
            },
            ActionRequest::SetProjectParent {
                project_id: "p2".into(),
                parent_project_id: Some("p1".into()),
            },
            ActionRequest::SetProjectParent {
                project_id: "p2".into(),
                parent_project_id: None,
            },
            ActionRequest::CloneProject {
                start_page: false,
                url: "https://github.com/user/my-project.git".into(),
                parent_dir: "/home/user/projects".into(),
                directory: "my-project".into(),
                name: "My Project".into(),
            },
            ActionRequest::ReorderProjectInFolder {
                folder_id: "f1".into(),
                project_id: "p1".into(),
                new_index: 2,
            },
            ActionRequest::SetProjectColor {
                project_id: "p1".into(),
                color: FolderColor::Green,
            },
            ActionRequest::SetFolderColor {
                folder_id: "f1".into(),
                color: FolderColor::Purple,
            },
            ActionRequest::StartService {
                project_id: "p1".into(),
                service_name: "vite".into(),
            },
            ActionRequest::StopService {
                project_id: "p1".into(),
                service_name: "vite".into(),
            },
            ActionRequest::RestartService {
                project_id: "p1".into(),
                service_name: "vite".into(),
            },
            ActionRequest::StartAllServices {
                project_id: "p1".into(),
            },
            ActionRequest::StopAllServices {
                project_id: "p1".into(),
            },
            ActionRequest::ReloadServices {
                project_id: "p1".into(),
            },
            ActionRequest::ResolveTerminalPath {
                terminal_id: "t1".into(),
                path: "../notes".into(),
            },
            ActionRequest::ResolvePath {
                path: "/srv/apps".into(),
            },
            ActionRequest::ListPathDirectory {
                root: "/srv/apps".into(),
                relative_path: "demo".into(),
                show_ignored: false,
            },
            ActionRequest::ReadPathFile {
                root: "/srv/apps".into(),
                relative_path: "demo/README.md".into(),
            },
            ActionRequest::RenamePath {
                root: "/srv/apps".into(),
                relative_path: "demo/old.txt".into(),
                new_name: "new.txt".into(),
            },
            ActionRequest::RenameFile {
                project_id: "p1".into(),
                relative_path: "src/main.rs".into(),
                new_name: "lib.rs".into(),
            },
            ActionRequest::DeleteFile {
                project_id: "p1".into(),
                relative_path: "src/main.rs".into(),
            },
            ActionRequest::CreateFile {
                project_id: "p1".into(),
                relative_path: "src/new.rs".into(),
            },
            ActionRequest::CreateDirectory {
                project_id: "p1".into(),
                relative_path: "src/new_dir".into(),
            },
            ActionRequest::RenameProject {
                project_id: "p1".into(),
                name: "New Name".into(),
            },
            ActionRequest::RenameProjectDirectory {
                project_id: "p1".into(),
                new_name: "new-dir".into(),
            },
            ActionRequest::ChangeProjectPath {
                project_id: "p1".into(),
                new_path: "/tmp/moved".into(),
            },
            ActionRequest::DeleteProject {
                project_id: "p1".into(),
            },
            ActionRequest::SetProjectShowInOverview {
                project_id: "p1".into(),
                show: false,
                window: None,
            },
            ActionRequest::RemoveWorktreeProject {
                project_id: "p1".into(),
                force: true,
            },
            ActionRequest::ForceRemoveWorktreeProject {
                project_id: "p1".into(),
                ignore_failed_hook: true,
            },
            ActionRequest::AddDiscoveredWorktree {
                parent_project_id: "p1".into(),
                worktree_path: "/home/user/projects/my-project-wt".into(),
                branch: "feature/x".into(),
                start_page: true,
            },
            ActionRequest::RerunHook {
                project_id: "p1".into(),
                terminal_id: "h1".into(),
            },
            ActionRequest::DismissHook {
                project_id: "p1".into(),
                terminal_id: "h1".into(),
            },
            ActionRequest::CreateFolder {
                name: "My Folder".into(),
            },
            ActionRequest::DeleteFolder {
                folder_id: "f1".into(),
            },
            ActionRequest::RenameFolder {
                folder_id: "f1".into(),
                name: "Renamed".into(),
            },
            ActionRequest::MoveProjectToFolder {
                project_id: "p1".into(),
                folder_id: "f1".into(),
                position: Some(0),
            },
            ActionRequest::MoveProjectOutOfFolder {
                project_id: "p1".into(),
                top_level_index: 0,
            },
            ActionRequest::MoveProject {
                project_id: "p1".into(),
                new_index: 1,
            },
            ActionRequest::MoveItemInOrder {
                item_id: "f1".into(),
                new_index: 0,
            },
            ActionRequest::ToggleProjectPinned {
                project_id: "p1".into(),
            },
            ActionRequest::ReorderWorktree {
                parent_id: "p1".into(),
                worktree_id: "w1".into(),
                new_index: 0,
            },
            ActionRequest::SetWorktreeColorOverride {
                project_id: "p1".into(),
                color: Some(FolderColor::Blue),
            },
            ActionRequest::ListSessions,
            ActionRequest::LoadSession {
                name: "work".into(),
            },
            ActionRequest::SaveSession {
                name: "work".into(),
            },
            ActionRequest::RenameSession {
                old_name: "work".into(),
                new_name: "renamed".into(),
            },
            ActionRequest::DeleteSession {
                name: "work".into(),
            },
            ActionRequest::ImportWorkspace {
                path: "/tmp/ws.json".into(),
            },
            ActionRequest::ExportWorkspace {
                path: "/tmp/ws.json".into(),
            },
        ];
        for action in actions {
            let json = serde_json::to_string(&action).unwrap();
            let _parsed: ActionRequest = serde_json::from_str(&json).unwrap();
        }
    }

    #[test]
    fn list_pull_requests_defaults_query_and_limit_when_absent() {
        let parsed: ActionRequest =
            serde_json::from_str(r#"{"action":"git_list_pull_requests","project_id":"p1"}"#)
                .unwrap();
        let ActionRequest::GitListPullRequests {
            project_id,
            limit,
            query,
        } = parsed
        else {
            panic!("expected GitListPullRequests, got {parsed:?}");
        };
        assert_eq!((project_id.as_str(), limit, query.as_str()), ("p1", 20, ""));
    }

    #[test]
    fn api_layout_node_collect_terminal_ids() {
        let layout = ApiLayoutNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![50.0, 50.0],
            children: vec![
                ApiLayoutNode::Terminal {
                    start_page: None,
                    terminal_id: Some("t1".into()),
                    minimized: false,
                    detached: false,
                    shell_type: ShellType::Default,
                    cols: None,
                    rows: None,
                },
                ApiLayoutNode::Tabs {
                    active_tab: 0,
                    children: vec![
                        ApiLayoutNode::Terminal {
                            start_page: None,
                            terminal_id: Some("t2".into()),
                            minimized: false,
                            detached: false,
                            shell_type: ShellType::Default,
                            cols: None,
                            rows: None,
                        },
                        ApiLayoutNode::Terminal {
                            start_page: None,
                            terminal_id: None,
                            minimized: false,
                            detached: false,
                            shell_type: ShellType::Default,
                            cols: None,
                            rows: None,
                        },
                        ApiLayoutNode::Terminal {
                            start_page: None,
                            terminal_id: Some("t3".into()),
                            minimized: false,
                            detached: true,
                            shell_type: ShellType::Default,
                            cols: None,
                            rows: None,
                        },
                    ],
                },
            ],
        };
        let ids = layout.collect_terminal_ids();
        assert_eq!(ids, vec!["t1", "t2", "t3"]);
    }

    #[test]
    fn api_layout_node_defaults_shell_for_older_servers() {
        let json = r#"{"type":"terminal","terminal_id":"t1","minimized":false,"detached":false}"#;
        let node: ApiLayoutNode = serde_json::from_str(json).unwrap();
        let ApiLayoutNode::Terminal { shell_type, .. } = node else {
            panic!("expected terminal");
        };
        assert_eq!(shell_type, ShellType::Default);
    }

    #[test]
    fn force_remove_omits_an_unset_ignore_failed_hook() {
        let first = ActionRequest::ForceRemoveWorktreeProject {
            project_id: "p1".into(),
            ignore_failed_hook: false,
        };
        assert_eq!(
            serde_json::to_value(&first).unwrap(),
            serde_json::json!({ "action": "force_remove_worktree_project", "project_id": "p1" })
        );
    }

    #[test]
    fn read_content_omits_an_unset_scrollback_and_rejects_zero() {
        let plain = ActionRequest::ReadContent {
            terminal_id: "t1".into(),
            scrollback: None,
        };
        assert_eq!(
            serde_json::to_value(&plain).unwrap(),
            serde_json::json!({ "action": "read_content", "terminal_id": "t1" })
        );
        let zero = r#"{"action":"read_content","terminal_id":"t1","scrollback":0}"#;
        assert!(serde_json::from_str::<ActionRequest>(zero).is_err());
    }

    #[test]
    fn api_service_info_ports_round_trip() {
        let svc = ApiServiceInfo {
            name: "vite".into(),
            status: "running".into(),
            terminal_id: Some("t1".into()),
            ports: vec![3000, 5173],
            exit_code: None,
            kind: "okena".into(),
            is_extra: false,
        };
        let json = serde_json::to_string(&svc).unwrap();
        let parsed: ApiServiceInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.name, "vite");
        assert_eq!(parsed.ports, vec![3000, 5173]);

        // Test that ports defaults to empty when missing
        let json_no_ports = r#"{"name":"api","status":"stopped","terminal_id":null}"#;
        let parsed: ApiServiceInfo = serde_json::from_str(json_no_ports).unwrap();
        assert!(parsed.ports.is_empty());
    }

    #[test]
    fn api_window_round_trip() {
        let win = ApiWindow {
            id: "550e8400-e29b-41d4-a716-446655440000".into(),
            kind: "extra".into(),
            active: false,
            focused_project_id: Some("p1".into()),
            focused_terminal_id: Some("t1".into()),
            fullscreen: Some(ApiFullscreen {
                project_id: "p1".into(),
                terminal_id: "t1".into(),
            }),
            visible_project_ids: vec!["p1".into(), "p2".into(), "p3".into()],
            folder_filter: Some("f1".into()),
            bounds: Some(ApiWindowBounds {
                x: 100.0,
                y: 200.0,
                width: 1280.0,
                height: 720.0,
            }),
            sidebar_open: Some(false),
        };
        let json = serde_json::to_string(&win).unwrap();
        let parsed: ApiWindow = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.id, win.id);
        assert_eq!(parsed.kind, "extra");
        assert!(!parsed.active);
        assert_eq!(parsed.focused_project_id.as_deref(), Some("p1"));
        assert_eq!(parsed.focused_terminal_id.as_deref(), Some("t1"));
        assert_eq!(parsed.fullscreen.as_ref().unwrap().project_id, "p1");
        assert_eq!(parsed.visible_project_ids, vec!["p1", "p2", "p3"]);
        assert_eq!(parsed.folder_filter.as_deref(), Some("f1"));
        assert_eq!(parsed.bounds, win.bounds);
        assert_eq!(parsed.sidebar_open, Some(false));

        // Old-shape ApiWindow JSON missing all optional fields parses with defaults.
        let minimal = r#"{"id":"main","kind":"main","active":true}"#;
        let parsed: ApiWindow = serde_json::from_str(minimal).unwrap();
        assert_eq!(parsed.id, "main");
        assert_eq!(parsed.kind, "main");
        assert!(parsed.active);
        assert!(parsed.focused_project_id.is_none());
        assert!(parsed.focused_terminal_id.is_none());
        assert!(parsed.fullscreen.is_none());
        assert!(parsed.visible_project_ids.is_empty());
        assert!(parsed.folder_filter.is_none());
        assert!(parsed.bounds.is_none());
        assert!(parsed.sidebar_open.is_none());
    }

    #[test]
    fn action_target_window() {
        let focus = ActionRequest::FocusTerminal {
            project_id: "p1".into(),
            terminal_id: "t1".into(),
            window: Some("main".into()),
        };
        assert_eq!(focus.target_window(), Some("main"));

        let create = ActionRequest::CreateTerminal {
            start_page: false,
            project_id: "p1".into(),
        };
        assert_eq!(create.target_window(), None);

        // A per-window action with no explicit target also returns None.
        let show = ActionRequest::SetProjectShowInOverview {
            project_id: "p1".into(),
            show: true,
            window: None,
        };
        assert_eq!(show.target_window(), None);

        let layout = ActionRequest::SetProjectLayout {
            mode: ProjectLayoutMode::Grid,
            window: Some("main".into()),
        };
        assert_eq!(layout.target_window(), Some("main"));

        let lanes = ActionRequest::SetStatusLanes {
            project_id: "p1".into(),
            on: true,
            window: Some("main".into()),
        };
        assert_eq!(lanes.target_window(), Some("main"));

        let overview = ActionRequest::SetOverviewStatusLanes {
            on: true,
            window: Some("main".into()),
        };
        assert_eq!(overview.target_window(), Some("main"));
    }

    #[test]
    fn set_overview_status_lanes_wire_shape() {
        let action: ActionRequest =
            serde_json::from_str(r#"{"action":"set_overview_status_lanes","on":true}"#).unwrap();
        assert!(matches!(
            action,
            ActionRequest::SetOverviewStatusLanes {
                on: true,
                window: None
            }
        ));
        assert!(
            serde_json::from_str::<ActionRequest>(r#"{"action":"set_overview_status_lanes"}"#)
                .is_err(),
            "on is required: a lanes request always says which way"
        );
    }

    #[test]
    fn set_status_lanes_wire_shape() {
        let action: ActionRequest =
            serde_json::from_str(r#"{"action":"set_status_lanes","project_id":"p1","on":false}"#)
                .unwrap();
        assert!(matches!(
            action,
            ActionRequest::SetStatusLanes { ref project_id, on: false, window: None }
                if project_id == "p1"
        ));
        assert!(
            serde_json::from_str::<ActionRequest>(
                r#"{"action":"set_status_lanes","project_id":"p1"}"#
            )
            .is_err(),
            "on is required: a lanes request always says which way"
        );
    }

    #[test]
    fn set_project_layout_wire_shape() {
        let action: ActionRequest =
            serde_json::from_str(r#"{"action":"set_project_layout","mode":"grid"}"#).unwrap();
        assert!(matches!(
            action,
            ActionRequest::SetProjectLayout {
                mode: ProjectLayoutMode::Grid,
                window: None
            }
        ));
        assert!(
            serde_json::from_str::<ActionRequest>(
                r#"{"action":"set_project_layout","mode":"diagonal"}"#
            )
            .is_err()
        );
    }

    #[test]
    fn hook_execution_wire_round_trips() {
        let api = ApiHookExecution {
            id: 3,
            hook_type: "worktree_removed".into(),
            command: "echo x".into(),
            project_name: "proj".into(),
            status: ApiHookStatus::Failed {
                duration_ms: 12,
                exit_code: 1,
                stderr: "e".into(),
            },
            terminal_id: Some("t1".into()),
        };
        let json = serde_json::to_string(&api).unwrap();
        // Status is internally tagged by "state".
        assert!(json.contains("\"state\":\"failed\""));
        let back: ApiHookExecution = serde_json::from_str(&json).unwrap();
        assert_eq!(back, api);
    }

    #[test]
    fn state_response_defaults_hooks_when_absent() {
        // Snapshots from an older server omit `hooks`; it must default to empty.
        let json = r#"{"state_version":1,"projects":[],"focused_project_id":null,"fullscreen_terminal":null}"#;
        let parsed: StateResponse = serde_json::from_str(json).unwrap();
        assert!(parsed.hooks.is_empty());
    }
}
