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
    /// What okena's own processes and terminals hold. `None` from a daemon
    /// that predates it, or before its first measurement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<ApiProcessMemory>,
}

/// Resident memory of okena's daemon and of the process trees in its
/// terminals, in bytes.
///
/// A terminal's tree is its shell and everything under it — an agent CLI and
/// whatever that spawns. The daemon's figure is its own process alone: the
/// terminals it hosts are counted in `terminals_bytes`, never twice.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ApiProcessMemory {
    pub daemon_bytes: u64,
    /// Every terminal's tree, whether or not a project owns the terminal.
    pub terminals_bytes: u64,
    /// Per project: the trees of every terminal in it (splits, tabs and hook
    /// terminals alike). A project with no running process is left out.
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub projects: std::collections::HashMap<String, u64>,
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
    /// Whether this daemon sends git status as deltas to a stream that asks
    /// with `set_git_status_deltas`, and answers `git_pr_checks`. A client
    /// asks only when this is set, so an older daemon never sees the message.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub supports_git_status_deltas: bool,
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
    /// Extensions installed from git and run in the daemon, with what each
    /// one last drew.
    #[serde(default)]
    pub extensions: Vec<crate::extension::ApiExtension>,
    /// The profile's spaces, in selector order, Default first.
    ///
    /// Sent to every client because the selector is part of every client's
    /// sidebar and because `projects` carries rows from all of them — without
    /// this a client could not tell which of its projects belong to the space
    /// showing. Empty only from a daemon that predates spaces.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spaces: Vec<ApiSpace>,
    /// Which space is showing. One per profile: switching it in any client
    /// switches it in all of them.
    #[serde(default = "crate::spaces::default_space_id")]
    pub active_space: String,
    /// Whether this daemon's orchestrator is enabled (`automations.orchestrator.enabled`).
    /// Drives whether clients show the "Orchestrator · Not running" placeholder card.
    /// Defaults to `true` for older daemons that omit the field.
    #[serde(default = "default_true")]
    pub orchestrator_enabled: bool,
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
    /// The daemon's status board: the columns every `ApiProject::status` in
    /// this snapshot refers to. A status id means nothing without the board
    /// of the daemon that set it, so it travels with the projects. `None`
    /// from a daemon older than this field; a client then falls back to its
    /// own columns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_board: Option<ApiStatusBoard>,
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

/// One space on the wire.
///
/// Only what a client draws or needs to route by. A space's Library origins
/// and its task filters are settings, and clients read those
/// through `GetSettings` like every other setting — repeating them in every
/// state snapshot would put a kilobyte of config on the PTY hot path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiSpace {
    pub id: String,
    pub name: String,
    /// The task backend connection it reads, by connection id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
    /// Whether one of this space's agents is waiting on the user. What puts a
    /// mark on its dot while you are somewhere else.
    #[serde(default)]
    pub agent_waiting: bool,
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
    /// Whether it can merge: conflicts, reviews, open threads. Read with the
    /// PR itself, and only while it is open or a draft — a merged or closed PR
    /// has nothing left in its way. `None` otherwise, and on a host that cannot
    /// report it. Draft is `state`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readiness: Option<PrReadiness>,
    /// Readiness was not asked for this time: the repo rejected the fields
    /// recently, so okena asks without them until it checks again. Lets a row
    /// say so instead of passing for a clean PR with no reviews. Only set while
    /// the PR is open or a draft.
    #[serde(default, skip_serializing_if = "is_false")]
    pub readiness_unavailable: bool,
    /// The PR's entry in the base branch's GitHub merge queue. `None` when the
    /// PR is not queued, or the repository has no merge queue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_queue: Option<MergeQueueEntry>,
}

/// What stands between a pull request and merging it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrReadiness {
    pub merge_state: MergeState,
    /// `None` when the repo requires no review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_decision: Option<ReviewDecision>,
    /// Review threads nobody has resolved yet, among those read.
    #[serde(default)]
    pub unresolved_threads: usize,
    /// There were more threads than one request reads, so
    /// `unresolved_threads` is a floor, not a count.
    #[serde(default, skip_serializing_if = "is_false")]
    pub threads_truncated: bool,
}

pub(crate) fn is_false(value: &bool) -> bool {
    !*value
}

/// Whether a pull request merges cleanly into its base.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeState {
    Clean,
    Conflicting,
    /// Mergeable, but the base has moved on and the branch must catch up.
    Behind,
    /// GitHub has not worked it out yet. Never read as clean.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDecision {
    Approved,
    ChangesRequested,
    ReviewRequired,
    /// A decision a newer build reports that this one doesn't model. Decoded
    /// rather than failing the whole PR, and shown as nothing.
    #[serde(other)]
    Other,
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

/// One open pull request in a project's GitHub repository, whoever opened it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoPullRequest {
    /// Number, link, draft state, base branch and what stands in the way of
    /// merging it — the same facts a session's PR row shows.
    pub pr: PrInfo,
    pub title: String,
    /// Login of whoever opened it. `None` for an account since deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// Branch it was opened from.
    pub head: String,
    /// Repository that branch lives in, as `owner/name`. A fork's branch can
    /// share a name with a local one, so the branch alone does not say whose
    /// pull request this is. `None` when the repository is gone, or from a
    /// daemon that does not report it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_repo: Option<String>,
    /// CI rollup of its head commit. A client that asked for git status
    /// deltas gets the counts and status only (`checks` empty) and reads the
    /// checks with [`ActionRequest::GitPrChecks`] when it shows them; any
    /// other client gets each check here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci: Option<CiCheckSummary>,
}

/// Daemon-resolved worktree paths for the worktree management popover.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiWorktreeEntry {
    pub worktree_path: String,
    pub project_path: String,
    pub branch: String,
    pub is_main: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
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
    /// Every open pull request in the project's GitHub repository, from anyone.
    /// A worktree carries its repository's list. `None` when the repository is
    /// not on github.com, no token is available, or no poll has answered yet;
    /// empty when nothing is open.
    ///
    /// On the wire a list shared by several projects is sent once: see
    /// `repo_pull_requests_from`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_pull_requests: Option<Vec<RepoPullRequest>>,
    /// Wire only: the id of the project whose `repo_pull_requests` is this
    /// project's list too. A repository's worktrees and sessions all show the
    /// same list, and one copy each made the status of a busy repository
    /// larger than a WebSocket message may be. Set by
    /// [`share_repo_pull_requests`] before sending; a client puts the list
    /// back with [`resolve_repo_pull_requests`] as it receives the statuses,
    /// so nothing past that point sees this field set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_pull_requests_from: Option<String>,
}

/// Before sending: keep each distinct pull request list on one project (the
/// smallest id among those that show it, so the choice is stable) and point
/// the others at it.
pub fn share_repo_pull_requests(statuses: &mut std::collections::HashMap<String, ApiGitStatus>) {
    let mut ids: Vec<String> = statuses
        .iter()
        .filter(|(_, s)| s.repo_pull_requests.as_ref().is_some_and(|l| !l.is_empty()))
        .map(|(id, _)| id.clone())
        .collect();
    ids.sort();
    let mut carriers: Vec<String> = Vec::new();
    for id in ids {
        let carrier = carriers
            .iter()
            .find(|c| statuses[*c].repo_pull_requests == statuses[&id].repo_pull_requests)
            .cloned();
        match carrier {
            Some(carrier) => {
                if let Some(status) = statuses.get_mut(&id) {
                    status.repo_pull_requests = None;
                    status.repo_pull_requests_from = Some(carrier);
                }
            }
            None => carriers.push(id),
        }
    }
}

/// On receipt: give every project that points at another project's pull
/// request list its own copy, and clear the pointer. A pointer at a project
/// that is not there leaves the list `None`.
pub fn resolve_repo_pull_requests<'a>(statuses: impl IntoIterator<Item = (&'a str, &'a mut ApiGitStatus)>) {
    let mut statuses: Vec<(&str, &mut ApiGitStatus)> = statuses.into_iter().collect();
    let lists: std::collections::HashMap<String, Vec<RepoPullRequest>> = statuses
        .iter()
        .filter_map(|(id, s)| Some(((*id).to_string(), s.repo_pull_requests.clone()?)))
        .collect();
    for (_, status) in &mut statuses {
        if let Some(from) = status.repo_pull_requests_from.take()
            && status.repo_pull_requests.is_none()
        {
            status.repo_pull_requests = lists.get(&from).cloned();
        }
    }
}

/// Drop each check from the CI rollups of every repository pull request list,
/// keeping the counts and status: what a client that reads checks on demand
/// ([`ActionRequest::GitPrChecks`]) is sent. A project's own `ci_checks`
/// keeps its checks.
pub fn strip_repo_pr_check_details<'a>(statuses: impl IntoIterator<Item = &'a mut ApiGitStatus>) {
    for status in statuses {
        for pr in status.repo_pull_requests.iter_mut().flatten() {
            if let Some(ci) = pr.ci.as_mut() {
                ci.checks = Vec::new();
            }
        }
    }
}

/// What changed between the git statuses a client was last sent and the
/// current ones, both as they go over the wire (after
/// [`share_repo_pull_requests`]): the projects whose status differs or is new,
/// and the ids that are gone.
///
/// A project that points at another's pull request list
/// (`repo_pull_requests_from`) is compared by that pointer, so a list that
/// changes re-sends its carrier alone, and a list that moves to another
/// carrier re-sends every project whose pointer moved with it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GitStatusDelta {
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub changed: std::collections::HashMap<String, ApiGitStatus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<String>,
}

impl GitStatusDelta {
    pub fn between(
        sent: &std::collections::HashMap<String, ApiGitStatus>,
        current: &std::collections::HashMap<String, ApiGitStatus>,
    ) -> Self {
        let changed = current
            .iter()
            .filter(|(id, status)| sent.get(*id) != Some(status))
            .map(|(id, status)| (id.clone(), status.clone()))
            .collect();
        let mut removed: Vec<String> = sent
            .keys()
            .filter(|id| !current.contains_key(*id))
            .cloned()
            .collect();
        removed.sort();
        Self { changed, removed }
    }

    pub fn is_empty(&self) -> bool {
        self.changed.is_empty() && self.removed.is_empty()
    }

    /// Apply to the statuses as they came over the wire, pointers unresolved:
    /// [`resolve_repo_pull_requests`] is run on a copy afterwards, so a later
    /// delta that changes only a carrier still reaches the projects pointing
    /// at it.
    pub fn apply_to(self, statuses: &mut std::collections::HashMap<String, ApiGitStatus>) {
        for id in &self.removed {
            statuses.remove(id);
        }
        statuses.extend(self.changed);
    }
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
    /// The space this project — and, when it is an agent session, its agent —
    /// belongs to. Crosses unchanged, like [`ApiFolder::space_id`].
    #[serde(default = "crate::spaces::default_space_id")]
    pub space_id: String,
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
    /// The harness task this project was started for, when it came from one.
    ///
    /// Unlike `worktree_info`/`worktree_ids`, this is *not* remote-id prefixed
    /// on the way across: a `TaskId` names the provider and that provider's own
    /// issue id, which mean the same thing on every okena instance. Reusing
    /// `crate::tasks::TaskRef` directly keeps the wire and local shapes from
    /// drifting — it holds no okena-side identifiers to translate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_ref: Option<crate::tasks::TaskRef>,
    /// Other tasks this project was started for, beside `task_ref`. Crosses
    /// unchanged, like it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_tasks: Vec<crate::tasks::TaskRef>,
    /// Repositories a worktree-less session was given, by project id. Plain
    /// ids like `worktree_ids`, prefixed the same way on a remote client.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repo_ids: Vec<String>,
    /// The agent session that started this one. A project id, prefixed on a
    /// remote client like `repo_ids`. Mirrors `ProjectData::started_by`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_by: Option<String>,
    /// Agent-reported status and produced assets for this session. Like
    /// `task_ref`, it holds no okena-side ids, so it crosses unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<crate::harness::AgentSessionState>,
    /// Verification runs this session's agents reported, oldest first. Held
    /// by the daemon only while it runs — see
    /// `ProjectData::verification_runs`. Terminal ids inside are the daemon's
    /// own, prefixed on the way in like every other terminal id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verification_runs: Vec<VerificationRun>,
    /// What the agent in each of this project's terminals is doing, keyed by
    /// terminal id. Decided by the daemon from the agent's own signals; only
    /// terminals running an agent appear.
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub agent_activity: std::collections::HashMap<String, crate::agent_activity::AgentActivity>,
    /// The OpenSpec change a spec session is drafting. A directory name, which
    /// means the same thing on either side, so it crosses unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_change: Option<String>,
    /// The knowledge origin a knowledge session is writing into, by key. Like
    /// `spec_change`, it names a thing both sides discover for themselves, so
    /// it crosses unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knowledge_root: Option<String>,
    /// What a scanning session maps, if it is one. Mirrors
    /// `ProjectData::project_scan`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_scan: Option<String>,
    /// The title a task-drafting session is working towards — the user's own
    /// words, so it crosses unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_draft: Option<String>,
    /// What a free-form agent session was started to do — the user's own words,
    /// so it crosses unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_session: Option<String>,
    /// What the session was started for, and on what. Names tasks by the
    /// session's `task_ref` and documents by root key and path, neither of
    /// which is an okena-side id, so it crosses unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_purpose: Option<crate::harness::AgentPurpose>,
    /// Projects a session's context lookups are scoped to. Mirrors
    /// `ProjectData::context_projects`; daemon-side ids, only read there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_projects: Vec<String>,
    /// When an agent session was closed (`AgentClose`), in Unix millis;
    /// `None` while it is open. Mirrors `ProjectData::closed_at`. Clients list
    /// a closed session in the Agents history instead of the Agents list, and
    /// leave it out of the overview and the waiting indicators.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<u64>,
    /// What the session's agent has used so far: its tokens, and its cost where
    /// the agent CLI reports one. Mirrors `ProjectData::agent_usage`; `None`
    /// when nothing is known, and from a daemon that predates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_usage: Option<crate::agent_usage::AgentUsage>,
    /// Whether a closed session's working directory is gone from the daemon's
    /// disk — its worktree was removed — so it cannot be reopened there.
    ///
    /// Decided by the daemon, whose disk it is: a remote client cannot look.
    /// Only checked for closed sessions; always false for everything else.
    /// serde-defaulted so an older daemon reads as "still there".
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cwd_missing: bool,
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
    /// Branch this worktree is checked out on.
    ///
    /// Carried because it is the worktree's identity to a reader, and a thin
    /// client has no other way to learn it: the paths are the daemon's and are
    /// deliberately not sent. Without it a client can only fall back to git
    /// status, which is empty until the first poll and absent for a worktree
    /// whose branch has no commits yet.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub branch_name: String,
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
    /// The space this folder belongs to. Crosses unchanged: a space id means
    /// the same thing on the daemon and in every client, and an older daemon
    /// that sends none reads as Default.
    #[serde(default = "crate::spaces::default_space_id")]
    pub space_id: String,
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
        /// The agent session's agent pane. Absent from ordinary panes and
        /// from older daemons.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        agent: bool,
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

// ── Verification runs ────────────────────────────────────────────────────────

/// How far one step of a verification run has got.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationStepState {
    /// Planned, not yet begun.
    #[default]
    Pending,
    Running,
    Passed,
    Failed,
    /// Not run: the agent decided it did not apply, or the run finished first.
    Skipped,
}

impl VerificationStepState {
    /// Whether the step has an outcome.
    pub const fn is_finished(self) -> bool {
        matches!(
            self,
            VerificationStepState::Passed
                | VerificationStepState::Failed
                | VerificationStepState::Skipped
        )
    }

    pub const fn label(self) -> &'static str {
        match self {
            VerificationStepState::Pending => "pending",
            VerificationStepState::Running => "running",
            VerificationStepState::Passed => "passed",
            VerificationStepState::Failed => "failed",
            VerificationStepState::Skipped => "skipped",
        }
    }
}

/// What an agent attached to a step to show its result.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VerificationEvidence {
    /// The last lines of the output that decided the step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_tail: Option<String>,
    /// A page the step checked, or a CI run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// An image on the agent's host, by path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_path: Option<String>,
}

impl VerificationEvidence {
    pub fn is_empty(&self) -> bool {
        self.log_tail.is_none() && self.url.is_none() && self.screenshot_path.is_none()
    }
}

/// One step of a run's plan, as the agent writes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationStepPlan {
    pub title: String,
    /// What passing this step shows to be true.
    #[serde(default)]
    pub proves: String,
}

/// One step of a verification run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationStep {
    pub title: String,
    /// What passing this step shows to be true.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub proves: String,
    #[serde(default)]
    pub state: VerificationStepState,
    /// Unix millis, stamped by the daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    /// Unix millis, stamped by the daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<u64>,
    /// The agent's one-line account of the result — for a failure, why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "VerificationEvidence::is_empty")]
    pub evidence: VerificationEvidence,
}

/// The agent's overall call on a finished run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationVerdict {
    Passed,
    Failed,
    /// The run could not settle it either way — an environment that would not
    /// start, a flaky dependency.
    Inconclusive,
}

impl VerificationVerdict {
    pub const fn label(self) -> &'static str {
        match self {
            VerificationVerdict::Passed => "passed",
            VerificationVerdict::Failed => "failed",
            VerificationVerdict::Inconclusive => "inconclusive",
        }
    }
}

/// An agent verifying its work: a plan of steps, each advancing to a result.
///
/// Belongs to the agent session whose terminal reported it, and carries the
/// task and worktree that session was started for, as they were when the run
/// began — so a run still says what it verified after the session moves on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationRun {
    pub id: String,
    /// The agent's terminal. A session with several agents keeps a run each.
    pub terminal_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<crate::tasks::TaskRef>,
    /// The checkout the session works in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// Unix millis the plan was first submitted.
    pub created_at: u64,
    /// Unix millis the agent closed the run. `None` while it is open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<VerificationVerdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// The plan, in the order it is run.
    #[serde(default)]
    pub steps: Vec<VerificationStep>,
}

impl VerificationRun {
    /// Whether any step has left `pending`. A started run's plan is fixed.
    pub fn has_started(&self) -> bool {
        self.steps
            .iter()
            .any(|s| s.state != VerificationStepState::Pending)
    }

    pub fn is_finished(&self) -> bool {
        self.finished_at.is_some()
    }
}

/// A movable, persistent pane which has not yet created a terminal process.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartPage {
    pub id: String,
    pub cwd: String,
}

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
        /// Shell for the new pane. `None` keeps the existing behaviour — the
        /// project's default, else the global one — so callers that don't care
        /// are unaffected. Set it to open the pane directly on a coding agent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shell_type: Option<ShellType>,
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
        /// Shell for the new tab. `None` keeps the existing behaviour.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shell_type: Option<ShellType>,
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
    /// The checks of one open pull request in the project's repository: what
    /// a repository list's CI rollup leaves out for a client that asked for
    /// git status deltas. Replies a `CiCheckSummary`, or `null` for a pull
    /// request without checks. Answered from the poller's last list when it
    /// holds the pull request, else fetched.
    GitPrChecks {
        project_id: String,
        number: u32,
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
    // ─── Engineering harness: task-manager integration ────────────────────
    //
    // `provider` is a provider id (`"linear"`, `"azure_devops"`). An unknown id
    // is an error rather than a silent no-op, so a newer client asking an older
    // daemon for a provider it lacks says so plainly.
    /// Auth state for every known provider. Cheap and local — reads the stored
    /// credential, makes no network call.
    TasksAuthStatus,
    /// Store a personal API key or access token for `provider` and verify it
    /// with one live call. The key is written only if that call succeeds, so a
    /// typo can't leave a permanently-failing credential on disk.
    TasksConnectApiKey {
        provider: String,
        api_key: String,
        /// Where the token is valid. Required by Azure DevOps, whose tokens
        /// belong to one organization; ignored by Linear.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        organization_url: Option<String>,
    },
    /// Forget the stored credential for `provider`.
    TasksDisconnect {
        provider: String,
    },
    /// Tasks assigned to the authenticated user. Hits the provider's API.
    ///
    /// `provider` names a *connection*, not a provider kind — see
    /// `okena_tasks::provider_for`.
    TasksList {
        provider: String,
        /// The space's hard scope. Applied here, before the tasks reach any
        /// client, so "the filter bar cannot show anything outside the scope"
        /// holds for the Tasks view, the CLI and an agent over MCP alike —
        /// they are all looking at a list that never contained the rest.
        #[serde(default)]
        scope: crate::tasks::TaskScope,
    },
    /// Teams or projects the user can file a new task in.
    TaskContainers {
        provider: String,
        /// Narrow the offered containers to the ones the space's scope names,
        /// so a new task defaults to somewhere the space can actually see. Not
        /// a hard block: a create naming a container outside the scope still
        /// goes through, it just will not be listed.
        #[serde(default)]
        scope: crate::tasks::TaskScope,
    },
    /// Create a task, optionally as a child of another.
    ///
    /// `kind` is one of `epic` / `feature` / `story` / `defect` / `task`;
    /// unknown values fall back to `task` rather than failing, so a newer
    /// client asking an older daemon still gets a task.
    TaskCreate {
        provider: String,
        title: String,
        #[serde(default)]
        description: String,
        #[serde(default)]
        kind: String,
        /// Parent's provider id. A child inherits the parent's team, so
        /// `container_id` is ignored when this is set.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_external_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        container_id: Option<String>,
        /// Session to record the new task against, as something it produced.
        /// Set by okena's MCP for the agent that filed it; the harness's own
        /// form leaves it out.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
    },
    /// Sub-tasks of a task, whoever they are assigned to.
    TaskChildren {
        provider: String,
        task_external_id: String,
    },
    /// One task with its description, whoever it is assigned to.
    ///
    /// Here and in the edits below, `task_external_id` may be the provider's
    /// id or the display key (`QBL-371`, `#42`).
    TaskGet {
        provider: String,
        task_external_id: String,
    },
    /// Change a task's title and/or description. A field left out is left as
    /// it is; an empty description clears it.
    TaskUpdate {
        provider: String,
        task_external_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
    },
    /// Move a task to a normalized state. The provider picks its own state in
    /// that category, and the result is the task as it now reads.
    TaskSetState {
        provider: String,
        task_external_id: String,
        state: crate::tasks::TaskState,
    },
    /// Comment on a task. `body` is Markdown.
    TaskComment {
        provider: String,
        task_external_id: String,
        body: String,
    },
    /// Several tasks at once, by provider id: how a client refreshes the
    /// state of tasks it already holds. Ids the provider does not know are
    /// left out of the answer.
    TaskGetMany {
        provider: String,
        task_external_ids: Vec<String>,
    },
    /// The open tasks in one group — a Linear project, say — whoever they are
    /// assigned to: how a client shows the whole of a project rather than the
    /// asker's share of it. `group_id` is the provider's id for the group, as
    /// a task's `groups` carries it.
    TaskGroupList {
        provider: String,
        axis: crate::tasks::GroupAxis,
        group_id: String,
    },
    /// Start work on a task across one or more projects.
    ///
    /// Creates a worktree on the provider's branch name in every project in
    /// `project_ids`, then — when more than one is given — an agent session
    /// rooted above them so a single agent can see every worktree it was
    /// handed. Each created project is linked back to the task.
    ///
    /// `task_external_id` is the provider's own id (Linear's UUID), not the
    /// display key — the display key changes when an issue moves team.
    ///
    /// Partial failure is reported rather than rolled back: worktrees that were
    /// created stay created, and the result names which projects failed. Undoing
    /// a checkout that may already have an agent in it is worse than saying so.
    /// A start an agent makes (`started_by`) is the exception — see there.
    TaskStartWork {
        provider: String,
        task_external_id: String,
        /// Projects to create worktrees in. Must be non-empty.
        project_ids: Vec<String>,
        /// Directory the agent session runs in. Falls back to
        /// `settings.harness.agent_root`, then the parent of the first project.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_root: Option<String>,
        /// Branch (and therefore worktree) name. `None` uses the provider's own
        /// branch name for the task, which keeps its branch-to-issue linking
        /// working — override only when the user asked for a different name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        /// Agent to launch. `None` falls back to
        /// `settings.harness.agent_command`; an empty string explicitly starts
        /// no agent, so a caller can say "worktrees only" even when a default
        /// agent is configured.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_command: Option<String>,
        /// Model for this launch only. `None` runs the one the brief's template
        /// names for the agent (`okena_core::agent_model`); an empty string runs
        /// the CLI's own default; anything else is passed to the CLI as is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// Extra context for the agent's opening brief.
        ///
        /// How a coordinating agent tells one of its sub-agents what its share
        /// of the work is and what the others are handling — the task alone
        /// cannot say that, because the division is a decision somebody made
        /// about a set of tasks rather than a property of any one of them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        /// Brief the agent to split the task among sub-agents instead of
        /// doing it. The daemon fetches the sub-tasks itself — or, with
        /// `hand_picked`, the task and every task in `also`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        coordinate: bool,
        /// Other sub-tasks this agent's group covers, when a coordinator gave
        /// it several. okena words that in the `group-note` partial.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        also: Vec<String>,
        /// Sub-tasks being worked in parallel by other agents, when a task
        /// was fanned out. okena words that in the `fan-out-note` partial.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        siblings: Vec<String>,
        /// Branch names for tasks in `also` and `siblings`, keyed exactly as
        /// they are given there. `branch` names this task's own.
        ///
        /// Every task gets worktrees of its own on its own branch, so a name the
        /// user edited — or suffixed because an earlier run took it — has to
        /// reach the daemon per task. A task missing here keeps the provider's
        /// own branch name.
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        branches: std::collections::BTreeMap<String, String>,
        /// The user picked this task, `also` and `siblings` together, rather
        /// than a coordinator grouping a parent's sub-tasks.
        ///
        /// Changes what the agent is told, not what is created: a hand-picked
        /// group shares no parent and was not grouped because it cannot be
        /// verified apart, so the `picked-*` partials word it instead, and
        /// `coordinate` splits the picked tasks rather than sub-tasks.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        hand_picked: bool,
        /// Map entries, specs, knowledge, skills and agents picked for the
        /// agent. Re-resolved by the daemon; refs that no longer exist are
        /// dropped.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        context: Vec<crate::context::ContextRef>,
        /// The agent session making this start, by project id, when an agent
        /// is (`okena_start_work`). The new session is its sub-agent.
        ///
        /// Such a start is all or nothing, unlike one a person makes: nobody is
        /// watching to pick up the pieces, so anything that keeps the agent from
        /// starting in a worktree of every project fails the call, and what it
        /// had created by then is removed. A worktree an earlier start left for
        /// the task is used again rather than cut a second time.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_by: Option<String>,
        /// How the start treats the ticket's claim (`crate::claims`). The
        /// default refuses a ticket another session or machine works on;
        /// `override` is a person's "Start anyway". An older daemon ignores
        /// it and claims nothing.
        #[serde(default, skip_serializing_if = "crate::claims::StartClaim::is_check")]
        claim: crate::claims::StartClaim,
        /// A line added to the claim comment written on the ticket, such as
        /// which intake label picked it up.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        claim_note: Option<String>,
    },
    /// Tear down everything created for a task: the agent session, every
    /// worktree created for it, their terminals and the agent processes inside
    /// them.
    ///
    /// `project_id` may be any project linked to the task; the daemon resolves
    /// the rest from the shared task link. Destructive and not undoable — the
    /// caller is responsible for confirming with the user first.
    ///
    /// `force` is passed through to `git worktree remove`, which otherwise
    /// refuses to delete a checkout with uncommitted changes. Without it, a
    /// dirty worktree is reported as a failure and left on disk rather than
    /// silently discarding work. With it, the result's `discarded` names each
    /// worktree whose uncommitted changes went with it.
    ///
    /// `remove_worktrees` off keeps every worktree — checkout, branch and
    /// sidebar row — and only closes its terminals; the session still goes.
    /// `delete_branches` deletes each removed worktree's local branch with
    /// `git branch -D`, merged or not, and is ignored while worktrees are kept.
    /// Remote branches are never touched. Both default to what a client that
    /// predates them got: worktrees removed, branches kept.
    TaskDeleteWorkspace {
        project_id: String,
        #[serde(default)]
        force: bool,
        #[serde(default = "default_true")]
        remove_worktrees: bool,
        #[serde(default)]
        delete_branches: bool,
    },
    /// Start a free-form agent session the user configured themselves.
    ///
    /// The third way in, alongside starting work on a task and drafting a spec:
    /// same machinery — a session project, an agent with okena's MCP wired in —
    /// but the goal, working directory and context come from the user rather
    /// than from a task or a change.
    AgentStartSession {
        /// The user's own description of what the agent should do. Becomes its
        /// opening prompt.
        ///
        /// Required for a free-form session, which is nothing without it.
        /// Optional under a `brief`, whose flow says the standing part.
        goal: String,
        /// The standing job this session is for, which picks the flow its
        /// brief comes from. `None` is a free-form session, briefed by
        /// `agent-session` against `goal` alone.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        brief: Option<crate::harness::SessionBrief>,
        /// Short name for the session. Empty derives one from the goal.
        #[serde(default)]
        name: String,
        /// Directory the agent runs in. Empty falls back to
        /// `settings.harness.agent_root`, then the first selected project.
        #[serde(default)]
        root: String,
        /// Projects the agent should know about. Their paths go into the brief,
        /// so an agent rooted above them knows which ones it was pointed at.
        #[serde(default)]
        project_ids: Vec<String>,
        /// Agent to launch. `None` uses `settings.harness.agent_command`; an
        /// empty string opens the session on a plain shell.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_command: Option<String>,
        /// Model for this launch only. `None` runs the one the brief's template
        /// names for the agent (`okena_core::agent_model`); an empty string runs
        /// the CLI's own default; anything else is passed to the CLI as is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// Marks the session as drafting a task that does not exist yet,
        /// carrying the title the user typed.
        ///
        /// Distinct from `task`, which points at a task that already exists:
        /// this one is what the agent is going to produce.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_draft: Option<String>,
        /// Task this session is about, when it was started from one.
        ///
        /// Links the session to the task without making it a *work* session:
        /// an agent breaking a task down is not doing the task, so it gets no
        /// worktrees and must not move the task into "in progress".
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<crate::tasks::TaskRef>,
        /// Which card started the session, recorded on it so that card lists
        /// it and no other does. `None` for a session no card lists.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        purpose: Option<crate::harness::AgentPurpose>,
        /// Items picked for the agent, re-resolved by the daemon.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        context: Vec<crate::context::ContextRef>,
    },
    /// Search the launch-context index: map entries, specs, knowledge docs,
    /// skills and agents across every project and registered store.
    ///
    /// Items from `project_ids`, and from the stores they follow, rank above
    /// the rest. With `terminal_id` the search is an agent's own lookup: it is
    /// scoped to that session's projects and the stores they follow, and
    /// `project_ids` is ignored. Replies with a `ContextSearchResult`.
    ContextSearch {
        #[serde(default)]
        query: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        project_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminal_id: Option<String>,
        /// Most items to return. `None` is the daemon's default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    /// Record that an item was added, so it ranks higher next time.
    ContextHit {
        item: crate::context::ContextRef,
    },
    /// Read one item's file for a running agent, scoped like a `ContextSearch`
    /// with `terminal_id`. `path` is absolute, as a search returned it;
    /// anything outside the session's projects and followed stores is
    /// refused. Replies with a `ContextDocument`.
    ContextRead {
        terminal_id: String,
        path: String,
    },
    /// Render one launch brief, so a client can show or send it.
    ///
    /// The resolution — which knowledge store's `templates/` folder overrides
    /// okena's built-in for this flow — needs the store registry and lives in
    /// the daemon. A client that built its own prose would silently ignore an
    /// organisation's templates, so clients send the facts and get the text.
    PromptRender {
        /// Flow id, e.g. `break-down`. Unknown ids are refused rather than
        /// guessed at: a typo should be audible.
        flow: String,
        /// The flow's variables. Anything the flow does not declare is
        /// ignored; anything it declares and this omits renders verbatim and
        /// comes back in `unknown`.
        #[serde(default)]
        vars: std::collections::BTreeMap<String, String>,
    },
    // ─── Engineering harness: Library ─────────────────────────────────────
    //
    // Knowledge stores (ADR-0003), OpenSpec roots (https://openspec.dev/docs/stores)
    // and freeform folders of markdown are one set of typed origins
    // (`okena_core::library`, QBL-440), so there is one set of actions over
    // them. `root` is always an origin's Library key, which carries its type
    // (`knowledge:store:eng`, `spec:path:/work/app`, `freeform:path:/notes`);
    // the daemon refuses keys it did not discover itself, so a key cannot name
    // an arbitrary directory. Where an action only makes sense for one type —
    // overrides for knowledge, `defaultStore` for spec — the others are
    // refused with the reason.
    //
    // The daemon reads and writes the files itself (`okena-knowledge`,
    // `okena-openspec`), so nothing here needs the `openspec` CLI installed,
    // and whatever okena writes in a spec origin the CLI reads back. None of
    // these touch the workspace except the two that start an agent session,
    // so the daemon runs the rest off its lock.
    /// Every origin the active space reads, of every type, with health, sync
    /// state, project pointers, and OpenSpec's machine `defaultStore` — an
    /// `okena_core::library::LibraryOrigins`.
    LibraryOrigins,
    /// What one origin holds — an `okena_core::library::LibraryTree`, in its
    /// type's shape: a knowledge origin's entries, a spec origin's
    /// capabilities, changes and archive, a freeform origin's documents.
    ///
    /// `None` opens the default origin.
    LibraryTree {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root: Option<String>,
    },
    /// Read one file from an origin — an `okena_core::library::LibraryDocument`.
    ///
    /// `path` is relative to the origin, as `LibraryTree` returns it. The
    /// daemon refuses any path that resolves outside the origin, so a
    /// compromised or buggy client cannot use this to read arbitrary files.
    LibraryRead {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root: Option<String>,
        path: String,
    },
    /// Search every origin's files by name, path and content — an
    /// `okena_core::library::LibrarySearchResult`.
    ///
    /// `roots` are origin keys, `types` origin types and `kinds` what a
    /// knowledge file is; any left empty is no opinion. Values OR within a
    /// group and the groups AND with each other and the text
    /// (`okena_core::doc_search::library_matches`). A key the daemon did not
    /// discover matches nothing.
    LibrarySearch {
        #[serde(default)]
        query: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        roots: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        types: Vec<crate::library::OriginType>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        kinds: Vec<crate::doc_search::KnowledgeFacet>,
    },
    /// Replace one existing file in an origin. Replies with the new
    /// `revision`.
    ///
    /// `path` is checked exactly as `LibraryRead` checks it, so a write can no
    /// more land outside an origin than a read can leave one. `revision` is
    /// the one the read returned: when the file has changed since, the write
    /// is refused and nothing is written, so an agent editing the same file is
    /// never clobbered by a stale buffer.
    LibraryWrite {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root: Option<String>,
        path: String,
        content: String,
        revision: String,
    },
    /// Create a new file in an origin holding `content`. Replies with its
    /// normalized `path` and its `revision`.
    ///
    /// `path` must be a plain relative path — no `..`, no absolute path, no
    /// hidden names — whose existing folders resolve inside the origin, the
    /// way `LibraryRead` resolves a file. A file already there is refused,
    /// never replaced; the folders it needs are created.
    LibraryFileCreate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root: Option<String>,
        path: String,
        #[serde(default)]
        content: String,
    },
    /// Create a folder in an origin — a change directory under
    /// `openspec/changes/`, mostly. Checked like `LibraryFileCreate`; anything
    /// already at `path` is refused. Replies with the normalized `path`.
    LibraryFolderCreate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root: Option<String>,
        path: String,
    },
    /// Move one file within an origin. `from` is checked as `LibraryRead`
    /// checks a path and `to` as `LibraryFileCreate` does, so anything at `to`
    /// is refused. Replies with the normalized `path` it now has.
    LibraryFileRename {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root: Option<String>,
        from: String,
        to: String,
    },
    /// Delete one file in an origin, checked as `LibraryRead` checks a path.
    /// Folders are refused, so this never removes more than the file named.
    LibraryFileDelete {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root: Option<String>,
        path: String,
    },
    /// Which knowledge origins hold `path`, and which one a launch would
    /// actually use.
    ///
    /// Asked about a file in okena's read-only `okena-defaults` store, to show
    /// whether something already overrides it and to offer somewhere to put a
    /// copy. Replies with `{ path, layered, winner, roots: [{ key, name, kind,
    /// has }] }` in resolution order — every healthy knowledge origin except
    /// okena's own. `layered` is false for a path nothing overrides (a doc, an
    /// agent, the README), where the question does not apply. Spec and
    /// freeform origins never appear: they do not layer.
    LibraryOverrides {
        path: String,
    },
    /// Which knowledge origins hold a copy of each layered file, and which
    /// copy is applied.
    ///
    /// The whole picture at once rather than one file at a time, because both
    /// things that need it need it for a list: a template's detail page names
    /// every origin holding a copy, and the sidebar marks each template that
    /// has an override (QBL-426). Replies with `{ roots: [{ key, name, kind,
    /// builtin }], paths: { "<path in an origin>": { copies: [key…], applied }
    /// } }`. `roots` is layering order — every healthy knowledge origin,
    /// okena's own last, since it is not a layer but the compiled-in fallback
    /// made readable. `copies` are the origins where the file exists, in that
    /// order, and `applied` is the first one a launch would actually read,
    /// which is not the first copy when an earlier one is empty.
    LibraryLayering,
    /// Copy a file from okena's defaults into the knowledge origin `root`, at
    /// the same path.
    ///
    /// How a default is changed: the copy is yours to edit, and resolution
    /// prefers it. An existing file is never overwritten — it is opened
    /// instead, and the reply says which happened with `created`. Replies with
    /// `{ root, path, revision, created }`. An origin of another type is
    /// refused: only knowledge origins layer.
    LibraryOverride {
        /// Knowledge origin to put the copy in. Never okena's own store.
        root: String,
        /// File path relative to the defaults store, as `LibraryTree` gives
        /// it. The copy goes at the same path in `root`.
        path: String,
    },
    /// Clone a repository and add the checkout as an origin of `origin_type`:
    /// registered in okena's knowledge registry, in OpenSpec's machine
    /// registry (`openspec store register`), or listed in the space's
    /// freeform folders.
    LibraryStoreClone {
        #[serde(rename = "type")]
        origin_type: crate::library::OriginType,
        url: String,
        /// Destination folder. `None` clones into the type's `clone_dir` in
        /// the space's `library` setting, named the way `git clone` would.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    /// Add an existing folder as an origin of `origin_type`.
    ///
    /// A knowledge checkout's id is its committed identity, else its folder
    /// name. A spec root without `.openspec-store/store.yaml` becomes a store
    /// named `id`, else its folder name — `openspec store register <path>
    /// [--id <id>] --yes`. A freeform folder has no id.
    LibraryStoreRegister {
        #[serde(rename = "type")]
        origin_type: crate::library::OriginType,
        path: String,
        /// Spec only: the store id to give a root that has none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// Take an origin off the list. The folder stays on disk.
    ///
    /// A store is forgotten by its registry — okena's for knowledge,
    /// OpenSpec's for spec (`openspec store unregister <id>`). A folder is
    /// dropped from the space's settings. A project's origin cannot be
    /// removed here: it belongs to its repository.
    LibraryStoreUnregister {
        /// The origin's Library key.
        root: String,
    },
    /// Create a new origin of `origin_type` at `path`, with one initial commit
    /// when `init_git`, and add it as `LibraryStoreRegister` would.
    ///
    /// For spec this is `openspec store setup <id> --path <path> [--remote
    /// <url>]`.
    LibraryStoreSetup {
        #[serde(rename = "type")]
        origin_type: crate::library::OriginType,
        /// The store id. Freeform has none; it is used as the folder's title.
        id: String,
        path: String,
        /// Knowledge only: the store's display name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Knowledge only.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        /// Canonical clone source, recorded in a store's identity.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remote: Option<String>,
        #[serde(default = "crate::specs::default_init_git")]
        init_git: bool,
    },
    /// Set or clear OpenSpec's machine-wide `defaultStore` — `openspec config
    /// set|unset defaultStore`. Spec origins only; `id` is the store id.
    LibrarySetDefaultStore {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// `git fetch` in an origin's checkout. Replies with its sync state — an
    /// `okena_core::store_git::StoreGitStatus`. A project's origin is refused:
    /// its project's own git owns it.
    LibraryStoreFetch {
        root: String,
    },
    /// Fetch, then fast-forward an origin's checkout. Anything but a
    /// fast-forward of a clean checkout is refused with the reason. Replies
    /// with the sync state.
    LibraryStorePull {
        root: String,
    },
    /// Commit exactly `paths` in an origin's checkout with `message`.
    ///
    /// Every path must be one the sync state lists as changed — relative to
    /// the checkout, as listed — so a client cannot commit anything it was not
    /// shown. Anything else, staged or not, stays out of the commit. Nothing is
    /// pushed. Replies with the sync state after.
    LibraryStoreCommit {
        root: String,
        paths: Vec<String>,
        message: String,
    },
    /// Push an origin's checked-out branch to its upstream: a step of its
    /// own, so a failed push keeps the commit. Replies with the sync state
    /// after.
    LibraryStorePush {
        root: String,
    },
    /// Open an agent session in an origin, briefed to write there. What it
    /// writes is the origin type's own:
    ///
    /// - **spec** drafts a new OpenSpec change from `request`. okena scaffolds
    ///   `openspec/changes/<slug>/` first — the `.openspec.yaml` that
    ///   `openspec new change` writes, plus a stub proposal — so the change
    ///   exists and is browsable even if the agent is closed immediately; the
    ///   agent's job is the thinking, not the mkdir.
    /// - **knowledge** adds to or updates the knowledge there. Nothing is
    ///   scaffolded: where an entry belongs is the agent's call, made from the
    ///   layout the brief states and the entries already there.
    /// - **freeform** writes or updates documents in the folder. There is no
    ///   layout to state, so the brief tells the agent to follow what is
    ///   already there, and not to commit.
    ///
    /// Runs on the workspace path, since it creates a session project.
    LibraryDraft {
        /// Origin to draft in. `None` uses the default origin.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root: Option<String>,
        /// What to write, in the user's words.
        request: String,
        /// Spec only: directory name for the change. `None` derives one from
        /// `request`.
        ///
        /// Separate from the request because the request is a paragraph:
        /// slugging it directly produced a truncated, unreadable directory
        /// name, and the directory is the change's identity in OpenSpec.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Override the agent to launch. `None` uses
        /// `settings.harness.agent_command`; in a spec origin an empty string
        /// scaffolds the change and starts no agent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_command: Option<String>,
        /// Model for this launch only. `None` runs the one the brief's template
        /// names for the agent (`okena_core::agent_model`); an empty string runs
        /// the CLI's own default; anything else is passed to the CLI as is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// Items picked for the agent, re-resolved by the daemon.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        context: Vec<crate::context::ContextRef>,
    },
    /// Open an agent session on one file of a knowledge or spec origin,
    /// briefed to change it as `request` says.
    ///
    /// The agent edits only that file and commits nothing. The client refuses
    /// while the document has unsaved edits, so the two cannot conflict. Runs
    /// on the workspace path, since it creates a session project.
    LibraryRefineDocument {
        /// The origin's Library key.
        root: String,
        /// File path, relative to the origin.
        path: String,
        /// What to change, in the user's words.
        request: String,
        /// Override the agent to launch. `None` uses
        /// `settings.harness.agent_command`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_command: Option<String>,
        /// Model for this launch only. `None` runs the one the brief's template
        /// names for the agent (`okena_core::agent_model`); an empty string runs
        /// the CLI's own default; anything else is passed to the CLI as is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// Items picked for the agent, re-resolved by the daemon.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        context: Vec<crate::context::ContextRef>,
    },
    // ─── Project maps (ADR-0010) ───
    /// Open an agent session in a repository, briefed with the `project-map`
    /// skill to write or update the repository's map.
    ///
    /// okena decides the starting point — update a valid map, repair an
    /// invalid one, start from the repository's own docs, or from its code —
    /// and the agent writes into the repository's knowledge root, committing
    /// nothing. Refused on a worktree: a map describes the repository and is
    /// committed there. Runs on the workspace path, since it creates a session
    /// project.
    ProjectScan {
        project_id: String,
        /// Override the agent to launch. `None` uses
        /// `settings.harness.agent_command`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_command: Option<String>,
        /// Model for this launch only. `None` runs the one the brief's template
        /// names for the agent (`okena_core::agent_model`); an empty string runs
        /// the CLI's own default; anything else is passed to the CLI as is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    /// Read a project's map: not scanned, scanned, or invalid with its
    /// problems, and the knowledge root its docs are read from. Replies with a
    /// [`crate::project_map::ProjectMapReport`].
    ProjectMapRead {
        project_id: String,
    },
    /// Open one agent session over several repositories, briefed to find the
    /// links between them and write each into both projects' maps (ADR-0011).
    ///
    /// Refused with fewer than two, or with a worktree or agent session among
    /// them. The session runs at `settings.harness.agent_root`, else the
    /// parent folder of the first repository. Nothing is committed.
    ProjectsScan {
        project_ids: Vec<String>,
        /// Override the agent to launch. `None` uses
        /// `settings.harness.agent_command`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_command: Option<String>,
        /// Model for this launch only. `None` runs the one the brief's template
        /// names for the agent (`okena_core::agent_model`); an empty string runs
        /// the CLI's own default; anything else is passed to the CLI as is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    /// Match links across every repository with a map. Replies with a
    /// [`crate::project_map::ProjectLinks`].
    ProjectLinks,
    // ─── Extensions installed from git, run as WASM in the daemon ───
    /// Fetch an extension's source and read its manifest, for the user to
    /// approve. Replies with a [`crate::extension::ExtInstallPreview`].
    ExtensionPreview {
        source: crate::extension::ExtSource,
    },
    /// Install what a preview showed. `commit` is the preview's resolved
    /// commit (none for a local folder); `approved` must be exactly the
    /// permissions it listed. The extension is enabled once installed.
    ExtensionInstall {
        source: crate::extension::ExtSource,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        approved: crate::extension::ExtPermissions,
    },
    /// Fetch the newest commit of an installed extension's ref (or read its
    /// local folder) and reply with what updating would change, including
    /// permissions it adds, as an [`crate::extension::ExtInstallPreview`].
    ExtensionPreviewUpdate {
        id: String,
    },
    /// Update to `commit` from the update preview. `approved` is needed when
    /// the update asks for more permissions.
    ExtensionUpdate {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approved: Option<crate::extension::ExtPermissions>,
    },
    /// Ask each git-installed extension's remote whether its ref moved on.
    ExtensionCheckUpdates,
    /// Rebuild a locally installed extension from its folder and reload it.
    ExtensionReload {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approved: Option<crate::extension::ExtPermissions>,
    },
    /// Delete an extension, its files, data and settings.
    ExtensionRemove {
        id: String,
    },
    /// Refresh an extension's view now.
    ExtensionRefresh {
        id: String,
    },
    /// Run the dependency check again; the extension starts if it passes.
    ExtensionRecheck {
        id: String,
    },
    /// Run an extension action on `items` (row ids; empty for a view action)
    /// with its form's `inputs`. Replies with a
    /// [`crate::extension::ExtActionOutcome`]. The client asks the user to
    /// confirm a destructive action before sending this.
    ExtensionRunAction {
        id: String,
        /// The action's id (`action` names the request itself).
        action_id: String,
        #[serde(default)]
        items: Vec<String>,
        #[serde(default)]
        inputs: Vec<(String, String)>,
    },
    /// Answer an extension query; `args` and the reply are JSON.
    ExtensionQuery {
        id: String,
        query: String,
        #[serde(default)]
        args: serde_json::Value,
    },
    /// An agent's call, through okena's MCP, to the extension that started
    /// its session: the session holding `terminal_id` must have been started
    /// by that extension. Actions must be marked agent-callable; a
    /// destructive one waits until the user confirms it in okena.
    ExtensionAgentCall {
        terminal_id: String,
        call: crate::extension::ExtAgentCall,
    },
    /// What the agent in `terminal_id` may call, as an
    /// [`crate::extension::ExtAgentTools`]; an error when no extension
    /// started its session.
    ExtensionAgentTools {
        terminal_id: String,
    },
    /// The user's answer to a destructive action an agent asked for.
    ExtensionConfirm {
        id: String,
        confirmation: String,
        approve: bool,
    },
    // ─── Agent reporting (written by agents through okena's MCP server) ───
    /// Record something an agent produced against its session project.
    ///
    /// Appends rather than replaces: an agent opening a second PR should not
    /// erase the first. The daemon stamps `created_at` — agents have no
    /// reliable clock agreement with the host.
    AgentRegisterAsset {
        project_id: String,
        kind: String,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
        /// Branch the asset is on, so it merges into the branch okena detects.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
    },
    /// Set the free-text status an agent reports for its session.
    AgentReportStatus {
        project_id: String,
        status: String,
        /// Why the agent stopped, if it has. Absent from older agents.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<crate::harness::AgentState>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        question: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        suggestions: Vec<crate::harness::AgentSuggestion>,
        /// The terminal the agent reporting runs in. A *pane agent* — one
        /// opened in another pane of the session's window — has its report
        /// kept for its pane (`AgentSessionState::panes`) rather than taking
        /// over the session's own. Absent from older agents: the session's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminal_id: Option<String>,
    },
    /// Submit the plan for the verification run of the agent in `terminal_id`.
    ///
    /// Opens a run when the agent has none open, and replaces the plan of one
    /// no step of which has started. Refused once a step has started, rather
    /// than dropping the steps already done.
    AgentTestPlan {
        project_id: String,
        terminal_id: String,
        steps: Vec<VerificationStepPlan>,
    },
    /// Mark a step of the agent's open run as running. `step` counts from 1,
    /// as the plan is numbered.
    AgentTestStepStart {
        project_id: String,
        terminal_id: String,
        step: usize,
    },
    /// Record a step's outcome — passed, failed or skipped — with the agent's
    /// reason and whatever evidence it attaches.
    AgentTestStepResult {
        project_id: String,
        terminal_id: String,
        step: usize,
        outcome: VerificationStepState,
        reason: String,
        #[serde(default, skip_serializing_if = "VerificationEvidence::is_empty")]
        evidence: VerificationEvidence,
    },
    /// Close the agent's open run with an overall verdict. Steps it never
    /// reached are marked skipped.
    AgentTestRunFinish {
        project_id: String,
        terminal_id: String,
        verdict: VerificationVerdict,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    /// Type an instruction into a session's agent and submit it.
    ///
    /// A dedicated action rather than `SendText`: the daemon knows which of a
    /// session's terminals runs the agent, submits the text the way an agent's
    /// prompt needs, and clears the agent's "waiting on you" state in the same
    /// step — otherwise the attention flag would linger until the agent next
    /// reported, looking as though your answer had not arrived.
    AgentSendInstruction {
        project_id: String,
        text: String,
    },
    /// A lifecycle event an agent fired about itself through its native hooks
    /// (`okena agent-event`). Keyed by terminal, which the hook reads from its
    /// own `$OKENA_TERMINAL_ID`, so an agent can only speak for itself.
    AgentHookEvent {
        terminal_id: String,
        event: crate::agent_activity::AgentHookEvent,
        /// The directory a `git push` or `gh pr create` just ran in, when the
        /// hook saw one: the daemon records that branch on the session and
        /// looks its PR up now. Absent from hooks that saw no push, and from
        /// older CLIs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pushed_from: Option<String>,
    },
    /// What Claude Code's status line said about the session in `terminal_id`
    /// (`okena agent-event statusline`): the cost Claude itself has counted,
    /// which it writes to no file while it runs, and where its transcript is.
    /// Keyed by terminal like [`ActionRequest::AgentHookEvent`].
    AgentUsageReport {
        terminal_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost_usd: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transcript_path: Option<String>,
    },
    /// Restart a session's agent and resume its conversation.
    ///
    /// Distinct from closing the terminal and creating a new one, which starts
    /// a fresh conversation from the original brief: this brings back the same
    /// one, with everything the agent had read and been told.
    AgentRestart {
        project_id: String,
    },
    /// Start a session's agent again from its brief, in its own pane.
    ///
    /// A running agent is replaced; the session's other terminals are left
    /// as they are.
    AgentStart {
        project_id: String,
    },
    /// Stop a session's agent, keeping its pane in place as a stopped agent.
    ///
    /// Only the agent's process ends: the session's other terminals keep
    /// running, and Start or Resume bring the agent back in the same pane.
    AgentStop {
        project_id: String,
    },
    /// Close an agent session: stop its agent and move it to the Agents
    /// history.
    ///
    /// Closes every terminal in the session, as stopping does, and stamps
    /// `closed_at`. Nothing else changes: the session record — its reported
    /// status, assets, tracked PRs and launch command — and its worktrees and
    /// branches all stay, and the git poller keeps its PRs current. Only
    /// `AgentReopen` or a delete undoes it.
    AgentClose {
        project_id: String,
    },
    /// Bring a closed agent session back to the Agents list and start its
    /// agent again.
    ///
    /// `fresh` off resumes the conversation, as `AgentRestart` does; on starts
    /// a new one from the session's brief, for an agent okena cannot resume.
    /// Clears `closed_at` either way. Refused, with the session left closed,
    /// when its working directory no longer exists: its worktree was removed.
    AgentReopen {
        project_id: String,
        #[serde(default)]
        fresh: bool,
    },
    /// Move an agent session to another space, with every agent listed under
    /// it. `space` is the space's id or its name. Nothing stops: the agents
    /// keep running, and from then on read the new space's task connection.
    /// Refused for a project that is not an agent session, for one on a remote
    /// connection, and for a space that does not exist.
    AgentMoveToSpace {
        project_id: String,
        space: String,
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
    /// Nest an agent session under the session that started it, or, with
    /// `None`, stand it on its own. For links okena could not see being made:
    /// sessions brought in from another tool, or started outside okena.
    AgentSetStartedBy {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_by: Option<String>,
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

    // ── Spaces (QBL-430) ──────────────────────────────────────────────
    //
    // A space spans `settings.json` (its identity, connection, filters and
    // roots) and `workspace.json` (which projects are in it), so these are
    // their own actions rather than a `SetSettings` patch: only the daemon can
    // change both together, and a delete has to tear the projects down on the
    // way.
    /// Add a space and return it. Does not switch to it.
    SpaceCreate {
        name: String,
        /// Connection id to read tasks from. `None` is a space with no task
        /// backend yet.
        #[serde(default)]
        connection: Option<String>,
        /// The hard scope on that connection.
        #[serde(default)]
        tasks: crate::tasks::TaskScope,
    },
    /// Rename a space. Refused for Default.
    SpaceRename {
        space_id: String,
        name: String,
    },
    /// What a space holds, for the confirmation shown before deleting it:
    /// its projects and agents, by name.
    SpaceContents {
        space_id: String,
    },
    /// Delete a space, removing its projects and agents from okena and
    /// stopping their agents. Files on disk are not touched, and the
    /// connection it used is left alone. Refused for Default.
    SpaceDelete {
        space_id: String,
    },
    /// Switch to a space.
    SpaceActivate {
        space_id: String,
    },
    /// Switch to the next (`+1`) or previous (`-1`) space, wrapping.
    SpaceStep {
        by: i32,
    },
    /// Switch to the `n`th space, counting from 1. Past the end does nothing.
    SpaceActivateNth {
        n: u32,
    },
    /// Point a space at another task backend connection, or at none.
    SpaceSetConnection {
        space_id: String,
        #[serde(default)]
        connection: Option<String>,
    },
    /// Replace a space's hard task scope.
    SpaceSetFilters {
        space_id: String,
        tasks: crate::tasks::TaskScope,
    },
    /// Every task backend connection this profile holds.
    TaskConnections,
    /// Add a connection to `kind`, named `name`, and return it. Signing it in
    /// is a separate `TasksConnectApiKey` against the returned id.
    TaskConnectionAdd {
        kind: String,
        name: String,
    },
    /// Rename a connection.
    TaskConnectionRename {
        connection_id: String,
        name: String,
    },
    /// Forget a connection and its credential. Refused, naming them, while a
    /// space still reads it.
    TaskConnectionRemove {
        connection_id: String,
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

    // ── Automations (handled by the daemon's automations loop) ─────────
    /// What the automations are doing: each job with its next run, open
    /// sessions and recent runs; the intake's ledger; the last auto-approve
    /// pass. See `docs/reference/automations.md`.
    AutomationsStatus,
    /// Fire an automation job now, whatever its trigger says. `job` is its
    /// id or name. Replies with the run it recorded.
    AutomationsRun {
        job: String,
    },
    /// Run one Linear intake round now. With `dry_run` it only reports what
    /// it would start, and writes nothing.
    AutomationsIntakeRun {
        #[serde(default)]
        dry_run: bool,
    },
    /// Run one PR auto-approve pass now. With `dry_run` it reports what it
    /// would approve, and approves nothing.
    AutomationsApproveRun {
        #[serde(default)]
        dry_run: bool,
    },
    /// Set a secret on this machine (`slack_bot_token`, or `onepassword_token`:
    /// the 1Password service-account token secret files are fetched with), or
    /// remove it with an empty `value`. Written to the profile's
    /// `automations_secrets.json`, never to settings; the reply says which
    /// secrets are set, never their values.
    AutomationsSetSecret {
        name: String,
        #[serde(default)]
        value: String,
    },
    /// Whether GitHub, Linear and Slack answer on this machine, and which
    /// secrets are set: `{github, linear, slack: {ok, detail}, secrets}`.
    AutomationsIntegrations,
    /// The open pull requests with `gh`'s user's name on them, across every
    /// repository it can see: `{login, review_requested: [pr], authored:
    /// [pr]}`, each pr `{repo, number, title, url, author, draft, updated_at,
    /// review_decision, checks}`. For the Home page.
    PullRequestsMine,
    /// Loop an agent session: wake its agent whenever its PR has something
    /// new for it until the PR reaches `goal` (`reviewed` or `merged`; empty
    /// is `automations.loops.default_goal`). `None` stops the loop, and
    /// disarms the auto-merge it armed. Replies with the loop's phase. See
    /// `docs/reference/automations.md#loops`.
    LoopSet {
        project_id: String,
        #[serde(default)]
        goal: Option<String>,
    },
    /// Every loop: running ones, then the newest that ended.
    LoopStatus,

    // ── Orchestrator (handled by the daemon's automations loop) ─────────
    /// A tool of okena's MCP for steering sessions (`okena_list_sessions`,
    /// `okena_message_session`, …), called by the agent running in
    /// `terminal_id`. `tool` is its name with or without `okena_`. The daemon
    /// checks the caller against `automations.orchestrator.mode` before it
    /// does anything: the orchestrator session gets what its mode allows,
    /// every other session only the read tools. A refusal is an error that
    /// names the mode the tool needs. See
    /// `docs/reference/automations.md#orchestrator`.
    OrchestratorTool {
        terminal_id: String,
        tool: String,
        #[serde(default)]
        args: serde_json::Value,
    },
    /// Start this machine's orchestrator session, or hand back the one that
    /// is open. Replies `{project_id, started}`.
    OrchestratorOpen,
    /// The orchestrator: whether it is on, its mode, its session and how that
    /// session is doing, and the wakes sessions have set.
    OrchestratorStatus,

    // ── Handover (moving an agent session to another machine) ───────────
    /// Move an agent session to the machine behind the remote connection
    /// `to` (its name or id): stop its agent here, carry its checkout — the
    /// branch and every uncommitted change — and its conversation over, and
    /// resume the same conversation there. The session here is closed once
    /// the other machine has it; on any failure the agent is resumed here.
    /// Replies with the new session's id and directory on the other machine.
    /// See `docs/reference/handover.md`.
    AgentHandover {
        project_id: String,
        to: String,
    },
    /// Receiving side: one piece of a file of transfer `transfer`, base64.
    /// `append` off starts the file over. `name` is relative.
    AgentHandoverUpload {
        transfer: String,
        name: String,
        data: String,
        #[serde(default)]
        append: bool,
    },
    /// Receiving side: take over the session the bundle describes, from the
    /// files uploaded under its transfer.
    AgentHandoverReceive {
        bundle: crate::handover::HandoverBundle,
    },
    /// Receiving side, from the daemon itself once the snapshot is fetched:
    /// cut the worktree of `branch` in `repo_project_id`, lay the snapshot
    /// over it, place the conversation and start the session resuming it.
    AgentHandoverAttach {
        bundle: crate::handover::HandoverBundle,
        repo_project_id: String,
        branch: String,
    },
    /// Take over a conversation an agent CLI had outside okena, as a closed
    /// agent session in `root` (the directory the conversation was held in).
    /// Nothing is started: `AgentReopen` resumes the conversation by its id,
    /// once whatever ran it before has stopped. `task` links the session, and
    /// a worktree among `project_ids` that has no task yet, to a task.
    /// Refused for an agent okena cannot resume by id (anything but Claude
    /// Code). Replies `{project_id, existing}`; `existing` when a session
    /// already holds that conversation.
    AgentAdoptSession {
        name: String,
        root: String,
        /// The conversation's id, as the agent CLI names it (a UUID).
        conversation: String,
        #[serde(default)]
        project_ids: Vec<String>,
        /// Agent to resume with. `None` uses `settings.harness.agent_command`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_command: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<crate::tasks::TaskRef>,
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

    // ── AI proxy (app-scoped; handled at the remote bridge) ───────────
    /// Manage the host's AI proxy account pool. Replies with
    /// [`crate::ai_proxy::AiProxyState`].
    AiProxy {
        request: crate::ai_proxy::AiProxyCommand,
    },

    // ── Machines over SSH (handled by the daemon's `machines` module) ───
    /// Join a Linux box over SSH: probe it, install `okena-daemon` there (or
    /// keep an install of the same commit), run it, tunnel to it and pair.
    /// `destination` is what `ssh` takes (`user@host` or a config alias);
    /// `name` names the connection (default: the host); `repo_url` is the
    /// repository built from (default: `settings.machines.repo_url`);
    /// `reach` is how the desktop reaches the daemon there (default: a
    /// tunnel; `direct` for a box on a tailnet, at its host and the daemon's
    /// port). An okena the system installed there (a cmd-twr devbox image)
    /// is used, or its running daemon attached to, and nothing is built.
    /// Replies `{"job": id}` at once; follow it with `MachineJoinStatus`.
    /// See `docs/reference/remote.md` § Machines over SSH.
    MachineJoin {
        destination: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reach: Option<crate::machines::MachineReach>,
    },
    /// A join's steps, their state and log lines
    /// ([`crate::machines::MachineJob`]).
    MachineJoinStatus {
        job: String,
    },
    /// The machines joined over SSH and their tunnels
    /// ([`crate::machines::MachineInfo`] list).
    MachineList,
    /// Forget a machine joined over SSH (name or connection id): stop its
    /// tunnel and drop its connection. Its daemon keeps running on the box.
    MachineRemove {
        name: String,
    },
    /// What is set up on this machine and what is left: GitHub, git
    /// identity, the agent CLI, projects, the task tracker, Slack,
    /// automations, and a cmd-twr config to import when there is one.
    /// Replies a [`crate::setup::SetupStatus`]: `{rows: [{id, title, state,
    /// detail, hint}]}`. See `docs/reference/devbox.md` § Setup checklist.
    MachineSetupStatus,
    /// Apply a setup file to this machine, or with `dry_run` only say what
    /// applying would do. `file` is a [`crate::setup_file::SetupFile`] as
    /// JSON. Replies a [`crate::setup_file::SetupPlan`]: `{steps: [{id, kind,
    /// title, detail, state}]}`, in the order the steps run. One request: it
    /// answers when every step ended, so a clone is waited for. See
    /// `docs/reference/devbox.md` § Setup file.
    MachineSetupApply {
        file: serde_json::Value,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        dry_run: bool,
    },
    /// This machine's setup as a setup file: its repositories, the agent
    /// settings, the task tracker's kind and the automations, with what is
    /// personal replaced by a placeholder. Replies the
    /// [`crate::setup_file::SetupFile`].
    MachineSetupExport,
    /// Bring another tool's setup on this machine into okena. `source` is
    /// `cmd-twr`, the only one there is: its projects, worktrees, in-flight
    /// agent conversations, credentials and automations. With `dry_run` it
    /// only says what would happen and writes nothing. `disable_source` also
    /// switches off, in the source, each automation whose okena counterpart
    /// ended `done`, after backing its config up; without it those steps stay
    /// `todo` and both tools act on the same tickets and pull requests.
    /// Replies a [`crate::setup_file::SetupPlan`], like `MachineSetupApply`.
    /// No reply, step or log line carries a credential's value. See
    /// `docs/reference/devbox.md` § Import from cmd-twr.
    MachineImport {
        source: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        dry_run: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        disable_source: bool,
    },

    // ── Worktree setup (handled by the daemon) ──────────────────────────
    /// What a new worktree of this project's repository is set up with.
    /// Replies `{project_id, project, repository, effective, sources, ports}`:
    /// the project's own [`crate::worktree_setup::WorktreeSetup`], the one in
    /// the repository's `okena.yaml`, the merge of the two with the source of
    /// each field, and the ports assigned to `project_id` when it is a
    /// worktree. A worktree's id answers for its parent project, whose setup
    /// it is. See `docs/reference/worktrees.md`.
    GetWorktreeSetup {
        project_id: String,
    },
    /// Replace the project's own worktree setup (an empty one clears it, so
    /// the repository's applies again). A worktree's id sets its parent's. A
    /// setup with a path outside the repository or a bad port is refused
    /// whole. Existing worktrees are not touched.
    SetWorktreeSetup {
        project_id: String,
        setup: crate::worktree_setup::WorktreeSetup,
    },
    /// Fetch the effective setup's `secret_files` and write them into the
    /// project's main checkout (a worktree's id means its parent's). Replies
    /// `{project_id, path, items: [{kind, target, state, detail}]}`: one item
    /// per secret file, `done` (written), `skipped` (unchanged, or nothing
    /// could fetch it: no token, no provider) or `failed`. Contents are never
    /// in the reply. See `docs/reference/worktrees.md` § Secret files.
    WorktreeSetupSyncSecrets {
        project_id: String,
    },

    // ── Spec work (see `docs/reference/specs.md#spec-work`) ─────────────
    /// Start an agent that takes an idea through the OpenSpec process of the
    /// spec origin `root` (a Library key): the repository's own `/build`
    /// skill when it has one, else the OpenSpec CLI and okena's task tools.
    /// `sources` are compiled into the brief; the agent reads links with its
    /// own connectors. The session is linked to the change it will create
    /// (`AgentSessionState::spec`). Replies `{project_id, name, root}`.
    SpecBuildStart {
        root: String,
        title: String,
        #[serde(default)]
        description: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        sources: Vec<crate::spec_work::SpecSource>,
        /// `feature`, `bug`, `refactor` or `infra`, when the person said.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_command: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        context: Vec<crate::context::ContextRef>,
    },
    /// An agent says which OpenSpec change it works on and where it stands
    /// (`okena_report_spec`). Fields given replace the session's; the rest
    /// are kept.
    AgentReportSpec {
        project_id: String,
        spec: crate::spec_work::SpecLink,
    },
    /// The OpenSpec change a session works on — its own link, else the one
    /// of the session that started it — read from disk: groups, ticks,
    /// title, archived. Replies a [`crate::spec_work::SpecChangeStatus`];
    /// one with no `link` when the session is on no change.
    SpecChangeStatus {
        project_id: String,
    },

    // ─── Test environments (docs/reference/test-environments.md) ───
    /// Start a test environment for the session `project_id`: on this
    /// daemon's machine (its checkout's `test_env:`, else what detection
    /// finds, else the agent is asked to start one) or as a preview
    /// deployment. `checkout_id` picks the checkout when the session has
    /// several; `backend` is `local` or a shared backend's name. Replies the
    /// session's [`crate::test_env::TestEnvRecord`] for it.
    TestEnvStart {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        checkout_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        backend: Option<String>,
        #[serde(default)]
        target: crate::test_env::Target,
    },
    /// Stop the session's test environment of one checkout and target (the
    /// only one when `checkout_id` is absent). A preview is left deployed.
    TestEnvStop {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        checkout_id: Option<String>,
        #[serde(default)]
        target: crate::test_env::Target,
        /// Also take it off the session's panel.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        remove: bool,
    },
    /// An agent says where it started a test environment itself. Recorded on
    /// the session, so the link shows in its panel.
    TestEnvReport {
        project_id: String,
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        checkout_id: Option<String>,
        /// What it is: `web`, `api`, `preview`, or a word of the agent's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
        /// Short words shown beside it, such as the backend it talks to
        /// (`dev`, `staging`, `local`).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tags: Vec<String>,
        /// One line shown when its row is hovered.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
    },
    /// The session's test environments with their services' state, and what
    /// each checkout offers (backends, preview). `refresh` re-reads preview
    /// addresses from GitHub.
    TestEnvStatus {
        project_id: String,
        #[serde(default)]
        refresh: bool,
    },
    /// Open okena's own detection session for the repository of the
    /// session's checkout: an agent briefed (`test-env-detect`) to work out
    /// how the repository runs and propose a `test_env:` with
    /// [`ActionRequest::TestEnvPropose`]. Never the session's own agent. An
    /// open one is reused. `start`: start the session's environment with
    /// `backend` once the proposal is done.
    TestEnvDetect {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        checkout_id: Option<String>,
        #[serde(default)]
        start: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        backend: Option<String>,
    },
    /// A detection session's `test_env:` (YAML, with or without the
    /// `test_env:` key) for its repository. Validated, every mode planned;
    /// the reply lists what is wrong, else it is kept in okena's profile for
    /// the repository. `config` may be left out with `done`. `done` ends the
    /// detection: environments waiting for it start.
    TestEnvPropose {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        config: Option<String>,
        #[serde(default)]
        done: bool,
        /// The modes (backends) the session started and saw healthy.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        verified: Vec<String>,
        /// What a person should know: setup the session could not do.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        notes: Option<String>,
    },
    /// Write the repository's detected `test_env:` into the `okena.yaml` of
    /// its main checkout, keeping the file's other keys.
    TestEnvSave {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        checkout_id: Option<String>,
    },

    // ─── Agent studio (docs/reference/agent-studio.md) ───
    /// What only the daemon can read for a session's studio: its change, as
    /// `SpecChangeStatus` answers it, and the wireframes in the change's
    /// `design/` folder on this machine. Replies a
    /// [`crate::agent_studio::StudioFacts`]. A read; the client builds the
    /// graph from it and the workspace mirror.
    AgentStudio {
        project_id: String,
    },

    /// Look for the spec work a session belongs to (`crate::spec_detect`):
    /// its branches, worktrees, brief, tasks, files and PRs first, then — when
    /// they name nothing and the classifier has not run, or `again` — a small
    /// classifier agent run headless. Replies at once with what the first
    /// pass found; the classifier's answer lands on the session later.
    SpecDetect {
        project_id: String,
        /// Run both passes even if they ran before: the panel's Detect.
        #[serde(default)]
        again: bool,
    },
    /// The person links the session to spec work, or unlinks it (`None`). A
    /// link naming a ticket but no change is completed from the ticket.
    SpecLinkSet {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        link: Option<crate::spec_work::SpecLink>,
    },
    /// The person answers detection: `accept` its suggestion, `dismiss` it,
    /// or `undo` an automatic link.
    SpecDetectAnswer {
        project_id: String,
        answer: String,
    },
    /// What a session can be linked to: the open changes in the OpenSpec
    /// roots okena knows, and the person's Linear tickets with their
    /// projects.
    SpecCandidates {
        project_id: String,
    },
    /// Start an agent that turns a session's work into tracked work: `spec`
    /// writes an OpenSpec change describing what was built and what is left,
    /// with its Linear project and tickets; `task` files one Linear ticket.
    /// Either links the session to the result.
    SpecFromSession {
        project_id: String,
        /// `spec` or `task`.
        mode: String,
        /// Library key of the OpenSpec root, for `spec`; the session's own
        /// checkout's root when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_command: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    /// One group in full — a Linear project's write-up, lead, dates,
    /// milestones and every task in it, open or closed — answered as a
    /// [`crate::tasks::TaskGroupDetail`]. `group_id` is the provider's id, as
    /// a task's `groups` carries it.
    TaskGroupDetail {
        provider: String,
        axis: crate::tasks::GroupAxis,
        group_id: String,
    },
    /// Find an OpenSpec change by its id without a session on it: in the
    /// roots sessions' links name, the projects holding an `openspec/` tree
    /// and the machine's registered stores. Answered as a
    /// [`crate::spec_work::SpecChangeStatus`] whose `source` is unset when
    /// the change was not found.
    SpecChangeLocate {
        change: String,
    },

    // ─── Agent groups (docs/reference/agent-status.md#agent-groups) ───
    /// Start another agent on the same work as the session `project_id`: in
    /// its directory, on its task (linked, not a work session), carrying its
    /// OpenSpec link, and nested under its group's top session through
    /// `started_by`. Briefed to work alongside the group when the session has
    /// a change or a task; a bare agent otherwise. Replies
    /// `{project_id, name, root, group}`.
    AgentStartInGroup {
        project_id: String,
        /// Agent to launch. `None` runs the agent the session (else its
        /// group's top session) runs, then `settings.harness.agent_command`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_command: Option<String>,
        /// What to tell it. Empty composes the default for the group's work.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        goal: String,
    },

    // ─── Project runs (docs/reference/automations.md#project-runs) ───
    /// Run every ticket of one project (a Linear project, as `/build` files
    /// an OpenSpec change): agents in blocked-by order, up to
    /// `spec.max_parallel` at a time, each looped to `spec.goal`, then QA on
    /// the Verify ticket. Run by the daemon's automations loop, so it goes on
    /// with no client connected. Refused while automations or loops are off
    /// on this machine, or while another run on the same project is active.
    /// Replies the [`crate::project_run::ProjectRun`].
    ProjectRunStart {
        spec: crate::project_run::ProjectRunSpec,
    },
    /// The runs on this machine, active first, then the newest that ended:
    /// `{runs: [ProjectRun]}`. With `group_id`, only that project's.
    ProjectRunStatus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group_id: Option<String>,
    },
    /// Steer a run: pause, resume, stop, change its parallelism, retry, skip
    /// or start a ticket now, add a note for later workers, message a
    /// worker, run QA again. Replies the run as it now is.
    ProjectRunControl {
        run_id: String,
        control: crate::project_run::RunControl,
    },

    // ─── Getting a PR reviewed (docs/reference/automations.md#loops) ───
    /// Who could review the PR at `pr_url`, which session `project_id`
    /// works on, best first: GitHub's suggestions, the loop's rotation,
    /// people who reviewed the repository's recent PRs. Replies
    /// [`crate::agent_loop::ReviewCandidates`], which says so when loops are
    /// off on this machine.
    PrReviewCandidates {
        project_id: String,
        pr_url: String,
    },
    /// Get the PR at `pr_url` reviewed and carried to merge: mark a draft
    /// ready, request a review from `reviewer` (`None`: the PR's requested
    /// reviewer, else the rotation's next login, else the best candidate),
    /// loop session `project_id` toward `merged` with that reviewer, and tell
    /// its agent. Replies `{reviewer, requested, ready, told_agent, loop}`.
    PrRequestReview {
        project_id: String,
        pr_url: String,
        #[serde(default)]
        reviewer: Option<String>,
    },
    // ─── Wireframes (docs/reference/wireframes.md) ───
    /// Register a wireframe, or a new revision of one, from the session
    /// `project_id` (the agent drawing it). Kept on the session that waits on
    /// it: the one whose placeholder names `project_id` as its maker, else
    /// `project_id` itself. Replies the [`crate::wireframe::WireframeRecord`].
    WireframeRegister {
        project_id: String,
        wireframe: crate::wireframe::WireframeUpdate,
    },
    /// The wireframes session `project_id` waits on or draws, with their
    /// feedback: `{wireframes: [WireframeRecord], owners: {id: project_id}}`.
    WireframeStatus {
        project_id: String,
    },
    /// A person's verdict on wireframe `wireframe_id` of session
    /// `project_id`: the status moves, and the agents are told (approval:
    /// the maker and the waiting session; changes: the maker, with the
    /// feedback). A `change:<id>` id adopts the change's `design/` screens
    /// into a record first. Replies `{wireframe, told: [project_id],
    /// shared: [ticket]}`.
    WireframeReview {
        project_id: String,
        wireframe_id: String,
        verdict: crate::wireframe::ReviewVerdict,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        screens: Vec<crate::wireframe::ScreenNote>,
    },
    /// Start a wireframe for session `project_id`: tell its own agent
    /// (`mode: agent`), start a wireframe agent in its group
    /// (`new_agent`), or only record that it is drawn on another machine
    /// (`elsewhere`, with `machine`). Briefed by the `wireframe-create` flow.
    /// Replies `{wireframe, started?: project_id, branch?, change?, origin?,
    /// root?}`.
    WireframeCreate {
        project_id: String,
        #[serde(default)]
        mode: crate::wireframe::CreateMode,
        /// What the person wants drawn, in their words.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        note: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
        /// For a wireframe drawn here for a session on another daemon: where
        /// its record is, and the branch to push the screens to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relay: Option<crate::wireframe::RelayRequest>,
    },
    /// Post wireframe `wireframe_id` of session `project_id` on its tickets
    /// (each PNG uploaded, one comment per ticket). Replies `{shared:
    /// [ticket], skipped: [reason]}`.
    WireframeShare {
        project_id: String,
        wireframe_id: String,
    },
    /// Ask the agent that drew wireframe `wireframe_id` to render `screen`
    /// (its `.jsx`) into the running OpenPencil app. Replies `{told}`.
    WireframeOpen {
        project_id: String,
        wireframe_id: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        screen: String,
    },
    /// Open groups the authenticated user leads or is a member of — Linear
    /// projects — whether or not any of their tasks are assigned to them,
    /// narrowed by the space's `scope` like `TasksList`. Answered as
    /// `{provider, groups: [MemberGroup]}`, started first, then the most
    /// recently updated. A provider with no such notion answers no groups.
    TaskMemberGroups {
        provider: String,
        #[serde(default)]
        scope: crate::tasks::TaskScope,
    },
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

fn default_true() -> bool {
    true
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
    fn status_with_prs(numbers: &[u32]) -> ApiGitStatus {
        ApiGitStatus {
            repo_pull_requests: Some(
                numbers
                    .iter()
                    .map(|n| {
                        serde_json::from_value(serde_json::json!({
                            "pr": {"number": n, "url": format!("https://github.com/o/r/pull/{n}"), "state": "Open"},
                            "title": "t",
                            "head": "b"
                        }))
                        .unwrap()
                    })
                    .collect(),
            ),
            ..Default::default()
        }
    }

    #[test]
    fn a_shared_pull_request_list_goes_over_the_wire_once_and_comes_back_whole() {
        let mut statuses: std::collections::HashMap<String, ApiGitStatus> = [
            ("b".to_string(), status_with_prs(&[1, 2])),
            ("a".to_string(), status_with_prs(&[1, 2])),
            ("c".to_string(), status_with_prs(&[1, 2])),
            ("other".to_string(), status_with_prs(&[7])),
            ("none".to_string(), ApiGitStatus::default()),
            ("empty".to_string(), status_with_prs(&[])),
        ]
        .into();
        let before = statuses.clone();

        share_repo_pull_requests(&mut statuses);
        assert!(statuses["a"].repo_pull_requests.is_some(), "smallest id carries it");
        for id in ["b", "c"] {
            assert!(statuses[id].repo_pull_requests.is_none());
            assert_eq!(statuses[id].repo_pull_requests_from.as_deref(), Some("a"));
        }
        assert!(statuses["other"].repo_pull_requests.is_some());
        assert_eq!(statuses["empty"].repo_pull_requests, Some(Vec::new()));
        assert!(statuses["none"].repo_pull_requests_from.is_none());

        // Through JSON, as a client gets it.
        let json = serde_json::to_string(&statuses).unwrap();
        let mut received: std::collections::HashMap<String, ApiGitStatus> =
            serde_json::from_str(&json).unwrap();
        resolve_repo_pull_requests(received.iter_mut().map(|(id, s)| (id.as_str(), s)));
        assert_eq!(
            serde_json::to_value(&received).unwrap(),
            serde_json::to_value(&before).unwrap()
        );
    }

    fn shared(statuses: &[(&str, ApiGitStatus)]) -> std::collections::HashMap<String, ApiGitStatus> {
        let mut statuses: std::collections::HashMap<String, ApiGitStatus> = statuses
            .iter()
            .map(|(id, status)| (id.to_string(), status.clone()))
            .collect();
        share_repo_pull_requests(&mut statuses);
        statuses
    }

    fn resolved(
        mut statuses: std::collections::HashMap<String, ApiGitStatus>,
    ) -> std::collections::HashMap<String, ApiGitStatus> {
        resolve_repo_pull_requests(statuses.iter_mut().map(|(id, s)| (id.as_str(), s)));
        statuses
    }

    #[test]
    fn a_delta_holds_the_changed_and_the_removed_and_nothing_else() {
        let sent = shared(&[
            ("a", status_with_prs(&[1])),
            ("b", status_with_prs(&[1])),
            ("c", ApiGitStatus::default()),
            ("d", ApiGitStatus::default()),
        ]);
        assert!(GitStatusDelta::between(&sent, &sent).is_empty(), "unchanged");

        let c = ApiGitStatus {
            lines_added: 4,
            ..Default::default()
        };
        let current = shared(&[
            ("a", status_with_prs(&[1])),
            ("b", status_with_prs(&[1])),
            ("c", c),
            ("e", ApiGitStatus::default()),
        ]);
        let delta = GitStatusDelta::between(&sent, &current);
        let mut changed: Vec<&str> = delta.changed.keys().map(String::as_str).collect();
        changed.sort();
        assert_eq!(changed, ["c", "e"], "the changed one and the new one");
        assert_eq!(delta.removed, ["d"]);

        // Through JSON, onto what the client holds.
        let json = serde_json::to_string(&delta).unwrap();
        let mut held = sent.clone();
        serde_json::from_str::<GitStatusDelta>(&json).unwrap().apply_to(&mut held);
        assert_eq!(held, current);
        // An empty delta reads back from an empty object.
        assert!(serde_json::from_str::<GitStatusDelta>("{}").unwrap().is_empty());
    }

    #[test]
    fn a_delta_follows_a_list_to_its_new_carrier() {
        let sent = shared(&[
            ("a", status_with_prs(&[1])),
            ("b", status_with_prs(&[1])),
            ("c", status_with_prs(&[1])),
        ]);

        // The list changes: the carrier alone is re-sent.
        let current = shared(&[
            ("a", status_with_prs(&[1, 2])),
            ("b", status_with_prs(&[1, 2])),
            ("c", status_with_prs(&[1, 2])),
        ]);
        let delta = GitStatusDelta::between(&sent, &current);
        assert_eq!(delta.changed.keys().collect::<Vec<_>>(), ["a"]);
        let mut held = sent.clone();
        delta.apply_to(&mut held);
        assert_eq!(resolved(held.clone())["c"].repo_pull_requests, status_with_prs(&[1, 2]).repo_pull_requests);

        // The carrier goes: the next one carries, the rest are re-pointed.
        let current = shared(&[
            ("b", status_with_prs(&[1, 2])),
            ("c", status_with_prs(&[1, 2])),
        ]);
        let delta = GitStatusDelta::between(&held, &current);
        let mut changed: Vec<&str> = delta.changed.keys().map(String::as_str).collect();
        changed.sort();
        assert_eq!(changed, ["b", "c"]);
        assert_eq!(delta.removed, ["a"]);
        delta.apply_to(&mut held);
        let view = resolved(held);
        assert_eq!(view["b"].repo_pull_requests, status_with_prs(&[1, 2]).repo_pull_requests);
        assert_eq!(view["c"].repo_pull_requests, status_with_prs(&[1, 2]).repo_pull_requests);

        // The carrier stops showing the list (another branch's repository,
        // say): the pointers move even though their projects did not change.
        let sent = shared(&[("a", status_with_prs(&[1])), ("b", status_with_prs(&[1]))]);
        let current = shared(&[("a", ApiGitStatus::default()), ("b", status_with_prs(&[1]))]);
        let delta = GitStatusDelta::between(&sent, &current);
        assert_eq!(delta.changed.len(), 2, "the old carrier and the new one");
    }

    #[test]
    fn listed_prs_lose_their_checks_and_keep_their_counts() {
        let check = CiCheck {
            name: "test".into(),
            workflow: None,
            status: CiStatus::Success,
            is_skipped: false,
            link: None,
            description: None,
            elapsed_ms: 5,
        };
        let summary = CiCheckSummary {
            status: CiStatus::Success,
            passed: 1,
            failed: 0,
            pending: 0,
            total: 1,
            checks: vec![check],
        };
        let mut status = status_with_prs(&[1]);
        status.ci_checks = Some(summary.clone());
        status.repo_pull_requests.as_mut().unwrap()[0].ci = Some(summary.clone());

        strip_repo_pr_check_details([&mut status]);
        let listed = status.repo_pull_requests.as_ref().unwrap()[0].ci.as_ref().unwrap();
        assert!(listed.checks.is_empty());
        assert_eq!((listed.passed, listed.total, &listed.status), (1, 1, &CiStatus::Success));
        assert_eq!(status.ci_checks, Some(summary), "a project's own checks are whole");
    }

    #[test]
    fn a_state_from_a_daemon_without_deltas_says_so_by_saying_nothing() {
        let state: StateResponse = serde_json::from_value(serde_json::json!({
            "state_version": 1, "projects": [],
            "focused_project_id": null, "fullscreen_terminal": null,
        }))
        .unwrap();
        assert!(!state.supports_git_status_deltas);
    }

    #[test]
    fn git_pr_checks_is_asked_by_project_and_number() {
        let action: ActionRequest = serde_json::from_value(serde_json::json!({
            "action": "git_pr_checks", "project_id": "p1", "number": 12,
        }))
        .unwrap();
        assert!(matches!(
            action,
            ActionRequest::GitPrChecks { ref project_id, number: 12 } if project_id == "p1"
        ));
    }

    #[test]
    fn a_pointer_at_a_missing_project_leaves_no_list() {
        let status = ApiGitStatus {
            repo_pull_requests_from: Some("gone".into()),
            ..Default::default()
        };
        let mut statuses = [("p".to_string(), status)];
        resolve_repo_pull_requests(statuses.iter_mut().map(|(id, s)| (id.as_str(), s)));
        assert!(statuses[0].1.repo_pull_requests.is_none());
        assert!(statuses[0].1.repo_pull_requests_from.is_none());
    }

    use super::*;

    #[test]
    fn system_stats_from_a_daemon_without_memory_still_parse() {
        let json = r#"{"cpu_usage":12.5,"memory_used_bytes":1,"memory_total_bytes":2}"#;
        let stats: ApiSystemStats = serde_json::from_str(json).unwrap();
        assert_eq!(stats.memory, None);
    }

    #[test]
    fn system_stats_memory_round_trips() {
        let stats = ApiSystemStats {
            cpu_usage: 3.0,
            memory_used_bytes: 10,
            memory_total_bytes: 20,
            memory: Some(ApiProcessMemory {
                daemon_bytes: 100,
                terminals_bytes: 900,
                projects: [("p1".to_string(), 600)].into_iter().collect(),
            }),
        };
        let json = serde_json::to_string(&stats).unwrap();
        assert_eq!(
            serde_json::from_str::<ApiSystemStats>(&json).unwrap(),
            stats
        );
    }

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
            supports_git_status_deltas: false,
            projects: vec![ApiProject {
                space_id: crate::spaces::default_space_id(),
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
                            agent: false,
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
                                agent: false,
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
                task_ref: None,
                also_tasks: Vec::new(),
                repo_ids: Vec::new(),
                started_by: None,
                agent: None,
                agent_activity: Default::default(),
                spec_change: None,
                knowledge_root: None,
                project_scan: None,
                task_draft: None,
                custom_session: None,
                agent_purpose: None,
                context_projects: Vec::new(),
                closed_at: Some(1_700_000_500_000),
                agent_usage: Some(crate::agent_usage::AgentUsage {
                    tokens: 1_234_567,
                    output_only: false,
                    cost_usd: Some(1.25),
                }),
                cwd_missing: true,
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
                verification_runs: Vec::new(),
            }],
            focused_project_id: Some("p1".into()),
            fullscreen_terminal: None,
            project_order: vec!["folder1".into(), "p1".into()],
            folders: vec![ApiFolder {
                space_id: crate::spaces::default_space_id(),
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
            extensions: Vec::new(),
            spaces: vec![ApiSpace {
                id: "client-a".into(),
                name: "Client A".into(),
                connection: Some("linear-2".into()),
                agent_waiting: true,
            }],
            active_space: "client-a".into(),
            orchestrator_enabled: true,
            claude_dialogs: Default::default(),
            claude_sessions: Vec::new(),
            claude_pr_links: Default::default(),
            live_terminal_ids: Vec::new(),
            terminal_attention: Default::default(),
            status_board: None,
        };
        let json = serde_json::to_string(&resp).unwrap();
        let parsed: StateResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.state_version, 42);
        assert_eq!(parsed.projects.len(), 1);
        assert_eq!(parsed.projects[0].id, "p1");
        assert_eq!(parsed.projects[0].space_id, "default");
        assert_eq!(parsed.active_space, "client-a");
        assert_eq!(parsed.spaces, resp.spaces);
        assert!(matches!(parsed.projects[0].folder_color, FolderColor::Blue));
        assert!(parsed.projects[0].pinned);
        assert_eq!(parsed.projects[0].last_activity_at, Some(1_700_000_000_000));
        assert_eq!(parsed.projects[0].closed_at, Some(1_700_000_500_000));
        assert_eq!(parsed.projects[0].agent_usage, resp.projects[0].agent_usage);
        assert!(parsed.projects[0].cwd_missing);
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
        assert!(state.orchestrator_enabled);

        let disabled: StateResponse = serde_json::from_value(serde_json::json!({
            "state_version": 1,
            "projects": [],
            "focused_project_id": null,
            "fullscreen_terminal": null,
            "orchestrator_enabled": false,
        }))
        .unwrap();
        assert!(!disabled.orchestrator_enabled);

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
                readiness: None,
                readiness_unavailable: false,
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
            repo_pull_requests: Some(vec![RepoPullRequest {
                pr: PrInfo {
                    merge_queue: None,
                    url: "https://github.com/o/r/pull/9".into(),
                    state: PrState::Draft,
                    number: 9,
                    base: Some("main".into()),
                    readiness: Some(PrReadiness {
                        merge_state: MergeState::Conflicting,
                        review_decision: Some(ReviewDecision::ChangesRequested),
                        unresolved_threads: 2,
                        threads_truncated: false,
                    }),
                    readiness_unavailable: false,
                },
                title: "Someone else's change".into(),
                author: Some("someone".into()),
                head: "feat/other".into(),
                head_repo: None,
                ci: None,
            }]),
            repo_pull_requests_from: None,
        };
        let json = serde_json::to_string(&status).unwrap();
        let parsed: ApiGitStatus = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.pr_info, status.pr_info);
        assert_eq!(parsed.ci_checks, status.ci_checks);
        assert_eq!(parsed.repo_pull_requests, status.repo_pull_requests);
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
            readiness: None,
            readiness_unavailable: false,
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
        assert!(
            parsed.repo_pull_requests.is_none(),
            "no list is no section, not an empty one"
        );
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
                shell_type: None,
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
            ActionRequest::ContextSearch {
                query: "auth".into(),
                project_ids: vec!["p1".into()],
                terminal_id: None,
                limit: Some(20),
            },
            ActionRequest::LibrarySearch {
                query: "smoke".into(),
                roots: vec!["knowledge:store:acme".into()],
                types: vec![crate::library::OriginType::Knowledge],
                kinds: vec![crate::doc_search::KnowledgeFacet::Partial],
            },
            ActionRequest::LibrarySearch {
                query: "login".into(),
                roots: Vec::new(),
                types: Vec::new(),
                kinds: Vec::new(),
            },
            ActionRequest::LibraryStoreClone {
                origin_type: crate::library::OriginType::Freeform,
                url: "git@example.com:acme/notes.git".into(),
                path: None,
            },
            ActionRequest::LibraryStoreUnregister {
                root: "spec:store:plans".into(),
            },
            ActionRequest::ContextHit {
                item: crate::context::ContextRef {
                    kind: crate::context::ContextKind::Doc,
                    owner: crate::context::ContextOwner::store("store:acme"),
                    locator: "docs/principles.md".into(),
                },
            },
            ActionRequest::ContextRead {
                terminal_id: "t1".into(),
                path: "/x/docs/principles.md".into(),
            },
            ActionRequest::AgentStartSession {
                goal: "g".into(),
                brief: None,
                name: String::new(),
                root: String::new(),
                project_ids: vec!["p1".into()],
                agent_command: None,
                model: Some("sonnet".into()),
                task_draft: None,
                task: None,
                purpose: None,
                context: vec![crate::context::ContextRef {
                    kind: crate::context::ContextKind::MapEntry,
                    owner: crate::context::ContextOwner::project("p1"),
                    locator: "area:core".into(),
                }],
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
                shell_type: None,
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
            ActionRequest::GitPrChecks {
                project_id: "p1".into(),
                number: 12,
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
            ActionRequest::AgentSetStartedBy {
                project_id: "p1".into(),
                started_by: Some("p2".into()),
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
    fn a_project_from_an_older_daemon_is_open_with_its_directory_present() {
        let old: ApiProject = serde_json::from_value(serde_json::json!({
            "id": "s1", "name": "session", "path": "/tmp", "show_in_overview": true,
            "layout": null, "terminal_names": {}, "folder_color": "default",
        }))
        .unwrap();
        assert_eq!(old.closed_at, None);
        assert!(!old.cwd_missing);
        assert_eq!(old.agent_usage, None);
    }

    #[test]
    fn a_move_to_space_names_the_space_however_it_was_given() {
        let moved: ActionRequest = serde_json::from_value(serde_json::json!({
            "action": "agent_move_to_space", "project_id": "s1", "space": "Client A",
        }))
        .unwrap();
        assert!(matches!(
            moved,
            ActionRequest::AgentMoveToSpace { ref project_id, ref space }
                if project_id == "s1" && space == "Client A"
        ));
    }

    #[test]
    fn a_reopen_without_fresh_resumes() {
        let reopen: ActionRequest = serde_json::from_value(serde_json::json!({
            "action": "agent_reopen", "project_id": "s1",
        }))
        .unwrap();
        assert!(matches!(
            reopen,
            ActionRequest::AgentReopen { fresh: false, .. }
        ));
        let close: ActionRequest = serde_json::from_value(serde_json::json!({
            "action": "agent_close", "project_id": "s1",
        }))
        .unwrap();
        assert!(matches!(close, ActionRequest::AgentClose { .. }));
    }

    #[test]
    fn a_delete_without_the_teardown_choices_removes_worktrees_and_keeps_branches() {
        // What an older client, and a draft discard, sends: today's teardown.
        let old: ActionRequest = serde_json::from_value(serde_json::json!({
            "action": "task_delete_workspace", "project_id": "p1", "force": true,
        }))
        .unwrap();
        let ActionRequest::TaskDeleteWorkspace {
            force,
            remove_worktrees,
            delete_branches,
            ..
        } = old
        else {
            panic!("expected a delete");
        };
        assert!(force);
        assert!(remove_worktrees, "worktrees go unless asked to stay");
        assert!(!delete_branches, "branches stay unless asked to go");

        let partial: ActionRequest = serde_json::from_value(serde_json::json!({
            "action": "task_delete_workspace", "project_id": "p1",
            "remove_worktrees": false, "delete_branches": true,
        }))
        .unwrap();
        assert!(matches!(
            partial,
            ActionRequest::TaskDeleteWorkspace {
                force: false,
                remove_worktrees: false,
                delete_branches: true,
                ..
            }
        ));
    }

    #[test]
    fn a_start_says_which_session_made_it_only_when_an_agent_did() {
        // What `okena_start_work` sends: the coordinator's own session.
        let by_agent: ActionRequest = serde_json::from_value(serde_json::json!({
            "action": "task_start_work", "provider": "linear",
            "task_external_id": "QBL-2", "project_ids": ["p1"], "started_by": "coord",
        }))
        .unwrap();
        let ActionRequest::TaskStartWork { started_by, .. } = &by_agent else {
            panic!("expected a start");
        };
        assert_eq!(started_by.as_deref(), Some("coord"));

        // A person's start, and any client from before the field, names none —
        // and says nothing on the wire, so an older daemon still reads it.
        let by_person: ActionRequest = serde_json::from_value(serde_json::json!({
            "action": "task_start_work", "provider": "linear",
            "task_external_id": "QBL-2", "project_ids": ["p1"],
        }))
        .unwrap();
        let ActionRequest::TaskStartWork { started_by, .. } = &by_person else {
            panic!("expected a start");
        };
        assert!(started_by.is_none());
        let wire = serde_json::to_value(&by_person).unwrap();
        assert!(wire.get("started_by").is_none(), "{wire}");
    }

    #[test]
    fn a_start_checks_the_claim_unless_told_otherwise() {
        use crate::claims::StartClaim;
        let plain: ActionRequest = serde_json::from_value(serde_json::json!({
            "action": "task_start_work", "provider": "linear",
            "task_external_id": "ENG-1", "project_ids": ["p1"],
        }))
        .unwrap();
        let ActionRequest::TaskStartWork { claim, .. } = &plain else {
            panic!("expected a start");
        };
        assert_eq!(*claim, StartClaim::Check);
        // Nothing on the wire for the default: an older daemon reads it as
        // before.
        let wire = serde_json::to_value(&plain).unwrap();
        assert!(wire.get("claim").is_none(), "{wire}");

        let anyway: ActionRequest = serde_json::from_value(serde_json::json!({
            "action": "task_start_work", "provider": "linear",
            "task_external_id": "ENG-1", "project_ids": ["p1"],
            "claim": "override", "claim_note": "From `okena:build`.",
        }))
        .unwrap();
        let ActionRequest::TaskStartWork {
            claim, claim_note, ..
        } = &anyway
        else {
            panic!("expected a start");
        };
        assert_eq!(*claim, StartClaim::Override);
        assert_eq!(claim_note.as_deref(), Some("From `okena:build`."));
    }

    #[test]
    fn a_start_names_each_tasks_branch_and_an_older_one_still_decodes() {
        // An older client sends no `branches`: every task keeps the provider's.
        let old: ActionRequest = serde_json::from_value(serde_json::json!({
            "action": "task_start_work", "provider": "linear",
            "task_external_id": "u1", "project_ids": ["p1"], "also": ["QBL-2"],
        }))
        .unwrap();
        let ActionRequest::TaskStartWork { branches, .. } = old else {
            panic!("expected a start");
        };
        assert!(branches.is_empty());

        let named: ActionRequest = serde_json::from_value(serde_json::json!({
            "action": "task_start_work", "provider": "linear",
            "task_external_id": "u1", "project_ids": ["p1"], "also": ["QBL-2"],
            "branches": { "QBL-2": "feat/qbl-2-renamed" },
        }))
        .unwrap();
        let ActionRequest::TaskStartWork { branches, .. } = named else {
            panic!("expected a start");
        };
        assert_eq!(
            branches.get("QBL-2").map(String::as_str),
            Some("feat/qbl-2-renamed")
        );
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
                    agent: false,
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
                            agent: false,
                        },
                        ApiLayoutNode::Terminal {
                            start_page: None,
                            terminal_id: None,
                            minimized: false,
                            detached: false,
                            shell_type: ShellType::Default,
                            cols: None,
                            rows: None,
                            agent: false,
                        },
                        ApiLayoutNode::Terminal {
                            start_page: None,
                            terminal_id: Some("t3".into()),
                            minimized: false,
                            detached: true,
                            shell_type: ShellType::Default,
                            cols: None,
                            rows: None,
                            agent: false,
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
