use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use okena_core::agent_session::is_valid_transcript_path;
use okena_core::agent_status::AgentLifecycle;
use okena_core::claude_remote::{
    ApiClaudeDecision, ApiClaudeDialog, ApiClaudePrLink, ApiClaudePromptDelivery,
    ApiClaudeRunningSubagent, ApiClaudeSession, ApiClaudeSubagentList, ApiClaudeTranscriptPage,
    ClaudeHookRequest, ClaudeTerminalInfo,
};
use okena_core::keys::SpecialKey;
use parking_lot::Mutex;
use tokio::sync::{oneshot, watch};

use super::ClaudeRemoteError;
use super::channel::{ChannelState, Delivery, PollStart};
use super::decision::{cancelled_output, decided_output};
use super::hook_input::{HookEvent, HookInput, is_valid_agent_id};
use super::transcript::{
    TranscriptScan, has_transcript_extension, list_subagents, read_transcript,
    read_transcript_before, scan_transcript, subagent_transcript_path,
};
use crate::bridge::{BridgeMessage, BridgeSender, CommandResult, RemoteCommand};
use crate::types::ActionRequest;

/// The channel server re-polls after this; well below common HTTP idle limits.
const CHANNEL_POLL_TIMEOUT: Duration = Duration::from_secs(25);
/// Gap between pasting a prompt and pressing Enter, so the TUI has taken the
/// paste in before the submit arrives.
const ENTER_DELAY: Duration = Duration::from_millis(150);
/// How long a prompt Okena typed keeps the pane busy while no
/// `UserPromptSubmit` confirms it. A slash command, a swallowed paste or a
/// killed `claude` never confirms, and must not keep the pane busy for good.
const TYPED_PROMPT_GRACE: Duration = Duration::from_secs(5);
/// How long a prompt pushed to a channel not yet known to work may take to
/// show up as a `UserPromptSubmit` before it is typed instead. Well below the
/// CLI's 10 s request timeout.
const CHANNEL_CHECK_TIMEOUT: Duration = Duration::from_secs(5);
/// How often a session read may probe whether a hooked `claude` without a
/// polling channel still runs.
const LIVENESS_PROBE_INTERVAL: Duration = Duration::from_secs(5);
/// Per terminal, for the PTY queue and the channel queue each.
const MAX_QUEUED_PROMPTS: usize = 32;
const MAX_PROMPT_BYTES: usize = 64 * 1024;
/// Longer strings in a dialog's `tool_input` are cut for clients, which poll
/// the session every second; a `Write` can carry a whole file.
const MAX_DIALOG_STRING_BYTES: usize = 16 * 1024;
const TRUNCATION_MARK: &str = "\n… (truncated)";
/// Per terminal, for the running and the recently stopped ids each; a
/// `SubagentStop` lost with a crashed hook must not grow them.
const MAX_RUNNING_SUBAGENTS: usize = 64;
/// `comm` of the native `claude` binary in the pane's foreground.
const CLAUDE_COMMAND: &str = "claude";

/// Shared state between the `/v1/claude` routes and the daemon: open dialogs
/// (each held by a long-polling hook process), queued prompts and channel
/// attachments, keyed by terminal id.
pub struct ClaudeRemoteHub {
    bridge_tx: BridgeSender,
    state_version: Arc<watch::Sender<u64>>,
    terminals: Mutex<HashMap<String, TerminalState>>,
    next_id: AtomicU64,
    /// Random per hub, so a dialog id a client remembers from before a daemon
    /// restart never names a new dialog.
    dialog_id_prefix: String,
}

#[derive(Default)]
struct TerminalState {
    /// Oldest first.
    dialogs: Vec<OpenDialog>,
    session_id: Option<String>,
    transcript_path: Option<String>,
    /// `session_id` reported `SessionEnd`.
    session_ended: bool,
    hooks_attached: bool,
    /// From hooks only.
    busy: Option<bool>,
    /// When the running turn's `UserPromptSubmit` arrived, ms since the epoch.
    turn_started_ms: Option<u64>,
    /// The transcript ended the last turn, whose own `Stop` may still arrive.
    turn_ended_by_transcript: bool,
    /// The pane's shell ran nothing at the last liveness probe: the hooks'
    /// `claude` exited without `SessionEnd`. Its next hook clears it.
    gone: bool,
    liveness_probed_at: Option<Instant>,
    /// Counts accepted hooks, so a probe answered after a newer hook does not
    /// mark that hook's `claude` gone.
    hooks_seen: u64,
    /// A prompt Okena typed that Claude has not confirmed yet.
    typed_prompt: Option<TypedPrompt>,
    pty_queue: VecDeque<String>,
    channel: ChannelState,
    /// Between `SubagentStart` and `SubagentStop`, oldest first.
    running_subagents: Vec<ApiClaudeRunningSubagent>,
    /// Recently stopped ids: async hooks of a short subagent may report its
    /// stop before its start.
    stopped_subagents: VecDeque<String>,
    /// Pull requests of the transcript last read for this pane.
    scan: TranscriptScan,
}

enum PtyRoute {
    /// The pane is claimed for typing this.
    Type(String),
    Queued,
}

/// Where [`ClaudeRemoteHub::send_prompt`] goes on once the terminal is
/// unlocked.
enum PromptStep {
    /// Wait for `claude` to confirm the channel push of `text`.
    Check {
        confirmed: oneshot::Receiver<()>,
        text: String,
    },
    Pty(PtyRoute),
}

enum ChannelRoute {
    Push,
    /// Push, and wait for `claude` to confirm the channel works.
    Check,
    Skip,
}

struct TypedPrompt {
    /// Identifies this typing, so a failed one clears only its own marker.
    generation: u64,
    at: Instant,
}

struct OpenDialog {
    id: String,
    session_id: Option<String>,
    /// The subagent whose call raised the dialog; `None` for the main agent.
    /// A subagent shares its parent's `session_id`.
    agent_id: Option<String>,
    tool_name: String,
    tool_input: serde_json::Value,
    permission_suggestions: Vec<serde_json::Value>,
    created_at_ms: u64,
    /// Answers the hook's long-poll with what the hook prints.
    respond: oneshot::Sender<serde_json::Value>,
}

impl OpenDialog {
    fn to_api(&self) -> ApiClaudeDialog {
        ApiClaudeDialog {
            id: self.id.clone(),
            tool_name: self.tool_name.clone(),
            tool_input: truncate_long_strings(&self.tool_input),
            permission_suggestions: self.permission_suggestions.clone(),
            created_at_ms: self.created_at_ms,
        }
    }

    fn cancel(self) {
        // The hook may already be gone; nothing is waiting for the answer then.
        let _ = self.respond.send(cancelled_output());
    }
}

impl TerminalState {
    /// Whether a hook may update this pane's state. Event hooks run async and
    /// arrive out of order, so one from an ended or replaced session is stale.
    fn accepts(&self, input: &HookInput) -> bool {
        let Some(incoming) = input.session_id.as_deref() else {
            return false;
        };
        let current = self.session_id.as_deref() == Some(incoming);
        match input.event {
            // `claude --resume` starts an ended session again under its id.
            HookEvent::SessionStart => {
                !(current && self.session_ended) || input.source.as_deref() == Some("resume")
            }
            // With no live session, the first event adopts its own: the daemon
            // restarted while `claude` ran.
            _ if self.session_ended || self.session_id.is_none() => !current,
            _ => current,
        }
    }

    /// Note an accepted hook. Only a new session moves the session id and the
    /// transcript path.
    fn record_hook(&mut self, input: &HookInput) {
        self.hooks_attached = true;
        self.gone = false;
        self.hooks_seen += 1;
        if input.event == HookEvent::SessionStart || self.session_id != input.session_id {
            self.session_id = input.session_id.clone();
            self.transcript_path = input.transcript_path.clone();
            self.session_ended = false;
        }
        if let Some(session) = &self.session_id {
            self.channel.bind_check(session);
        }
    }

    /// A connected `claude`: hooks reported, or the channel server is polling.
    fn has_session(&self, now: Instant) -> bool {
        self.hooks_live() || self.channel.is_attached(now)
    }

    fn hooks_live(&self) -> bool {
        self.hooks_attached && !self.gone
    }

    /// Hooks report nothing while `claude` idles, and a polling channel
    /// already proves it runs.
    fn needs_liveness_probe(&self, now: Instant) -> bool {
        self.hooks_live()
            && !self.channel.is_attached(now)
            && self
                .liveness_probed_at
                .is_none_or(|at| now.saturating_duration_since(at) >= LIVENESS_PROBE_INTERVAL)
    }

    /// The hooks' `claude` exited without `SessionEnd` (killed, crashed): its
    /// state is void. Returns the dialogs to cancel.
    fn mark_gone(&mut self) -> Vec<OpenDialog> {
        self.gone = true;
        self.busy = None;
        self.turn_started_ms = None;
        self.turn_ended_by_transcript = false;
        self.running_subagents.clear();
        self.drop_undelivered_prompts(false);
        self.take_all_dialogs()
    }

    fn mark_busy(&mut self) {
        // Set on a turn's first event only when its `UserPromptSubmit` was
        // missed, as after a daemon restart.
        if self.turn_started_ms.is_none() {
            self.turn_started_ms = Some(now_ms());
        }
        self.busy = Some(true);
        self.turn_ended_by_transcript = false;
    }

    /// The turn is over: idle, its dialogs are answered, and the next queued
    /// prompt is due. Returns the dialogs to cancel and the prompt to type.
    fn end_turn(&mut self, generation: u64) -> (Vec<OpenDialog>, Option<(String, u64)>) {
        self.busy = Some(false);
        self.turn_started_ms = None;
        // A `Stop` arriving after the transcript already ended its turn must
        // not type a second queued prompt.
        let ended_already = std::mem::take(&mut self.turn_ended_by_transcript);
        let prompt = (!ended_already)
            .then(|| self.pty_queue.pop_front())
            .flatten()
            .map(|prompt| {
                self.typed_prompt = Some(TypedPrompt {
                    generation,
                    at: Instant::now(),
                });
                (prompt, generation)
            });
        (self.take_all_dialogs(), prompt)
    }

    /// Claude recorded the end of the running turn, which an interrupt does
    /// without a `Stop` hook.
    fn turn_recorded_over(&self, path: &Path) -> bool {
        self.busy == Some(true)
            && self.transcript_path.as_deref() == path.to_str()
            && self
                .scan
                .turn_ended_ms(path)
                .zip(self.turn_started_ms)
                .is_some_and(|(ended, started)| ended >= started)
    }

    fn typed_prompt_pending(&self, now: Instant) -> bool {
        self.typed_prompt
            .as_ref()
            .is_some_and(|typed| now.saturating_duration_since(typed.at) < TYPED_PROMPT_GRACE)
    }

    /// Hook state first, the daemon's `lifecycle` when no hook has reported.
    fn busy(&self, now: Instant, lifecycle: Option<AgentLifecycle>) -> Option<bool> {
        if self.typed_prompt_pending(now) || self.channel.checking() {
            return Some(true);
        }
        if self.gone {
            return None;
        }
        self.busy.or(lifecycle.map(lifecycle_is_busy))
    }

    /// Prompts for a session that has ended are not delivered to the next one,
    /// and whether the channel works is learned again for it. `starting`: a
    /// session started (already recorded), else one ended.
    fn drop_undelivered_prompts(&mut self, starting: bool) {
        let started = self.session_id.as_deref().filter(|_| starting);
        self.channel.cancel_check(started);
        self.pty_queue.clear();
        self.channel.clear_prompts();
        self.channel.forget_delivery();
        self.typed_prompt = None;
    }

    /// Whether `text` goes through the channel. A channel not yet known to
    /// work is tried on an idle `claude` only, where the prompt is submitted
    /// at once and its `UserPromptSubmit` can confirm it. A busy one gets the
    /// prompt queued for the pane, unless nothing can be typed into it (a
    /// `claude` started through a wrapper): the channel is its only way in.
    fn channel_route(&self, text: &str, now: Instant, info: &ClaudeTerminalInfo) -> ChannelRoute {
        if !self.channel.is_attached(now) || is_slash_command(text) {
            return ChannelRoute::Skip;
        }
        match self.channel.delivery() {
            Delivery::Confirmed => ChannelRoute::Push,
            Delivery::Ignored => ChannelRoute::Skip,
            Delivery::Unverified if self.busy(now, info.lifecycle) != Some(true) => {
                ChannelRoute::Check
            }
            // One untried prompt at a time.
            Delivery::Unverified if runs_claude(info) || self.channel.checking() => {
                ChannelRoute::Skip
            }
            Delivery::Unverified => ChannelRoute::Push,
        }
    }

    /// Claim the idle pane for typing `text`, or queue it for the next `Stop`.
    fn route_to_pty(
        &mut self,
        info: &ClaudeTerminalInfo,
        text: String,
        generation: u64,
        now: Instant,
    ) -> Result<PtyRoute, ClaudeRemoteError> {
        // Typing into a pane without Claude would run the prompt in a shell.
        // Hooks outlive a `claude` that crashed, so the foreground decides.
        if !runs_claude(info) || (!self.hooks_live() && info.lifecycle.is_none()) {
            return Err(ClaudeRemoteError::NoClaudeSession);
        }
        if self.busy(now, info.lifecycle) == Some(true) {
            if !self.hooks_live() {
                return Err(ClaudeRemoteError::Busy);
            }
            if self.pty_queue.len() >= MAX_QUEUED_PROMPTS {
                return Err(ClaudeRemoteError::QueueFull);
            }
            self.pty_queue.push_back(text);
            return Ok(PtyRoute::Queued);
        }
        self.typed_prompt = Some(TypedPrompt {
            generation,
            at: now,
        });
        Ok(PtyRoute::Type(text))
    }

    fn take_all_dialogs(&mut self) -> Vec<OpenDialog> {
        std::mem::take(&mut self.dialogs)
    }

    /// The dialog a `PostToolUse` for this call answers: the terminal resolved
    /// it before any remote client did. A dialog with the exact input wins over
    /// one that only [`same_call`] matches.
    fn take_matching_dialog(&mut self, input: &HookInput) -> Option<OpenDialog> {
        let candidate = |dialog: &OpenDialog| {
            dialog.session_id == input.session_id
                && dialog.agent_id == input.agent_id
                && Some(&dialog.tool_name) == input.tool_name.as_ref()
        };
        let index = self
            .dialogs
            .iter()
            .position(|dialog| candidate(dialog) && dialog.tool_input == input.tool_input)
            .or_else(|| {
                self.dialogs.iter().position(|dialog| {
                    candidate(dialog)
                        && same_call(&dialog.tool_name, &dialog.tool_input, &input.tool_input)
                })
            })?;
        Some(self.dialogs.remove(index))
    }

    fn start_subagent(&mut self, input: &HookInput) {
        let Some(agent_id) = input.agent_id.clone() else {
            return;
        };
        if self.running_subagents.len() >= MAX_RUNNING_SUBAGENTS
            || self.stopped_subagents.contains(&agent_id)
            || self
                .running_subagents
                .iter()
                .any(|subagent| subagent.agent_id == agent_id)
        {
            return;
        }
        self.running_subagents.push(ApiClaudeRunningSubagent {
            agent_id,
            agent_type: input.agent_type.clone().unwrap_or_default(),
        });
    }

    fn stop_subagent(&mut self, input: &HookInput) {
        let Some(agent_id) = input.agent_id.clone() else {
            return;
        };
        self.running_subagents
            .retain(|subagent| subagent.agent_id != agent_id);
        if self.stopped_subagents.len() >= MAX_RUNNING_SUBAGENTS {
            self.stopped_subagents.pop_front();
        }
        self.stopped_subagents.push_back(agent_id);
    }

    fn take_dialog(&mut self, dialog_id: &str) -> Option<OpenDialog> {
        let index = self
            .dialogs
            .iter()
            .position(|dialog| dialog.id == dialog_id)?;
        Some(self.dialogs.remove(index))
    }
}

/// Where a pane's transcript is read from, and which session it belongs to.
struct TranscriptSource {
    session_id: Option<String>,
    path: Option<String>,
}

impl ClaudeRemoteHub {
    /// `bridge_tx` reaches the daemon (terminal info, PTY writes);
    /// `state_version` is bumped whenever the open-dialog counts or the set of
    /// connected sessions change.
    pub fn new(bridge_tx: BridgeSender, state_version: Arc<watch::Sender<u64>>) -> Arc<Self> {
        Arc::new(Self {
            bridge_tx,
            state_version,
            terminals: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            dialog_id_prefix: format!("{:08x}", rand::random::<u32>()),
        })
    }

    /// Forget the panes that are not in `known_terminal_ids`: the daemon closed
    /// them. Their open dialogs fall back to the terminal.
    pub fn retain_terminals(&self, known_terminal_ids: &HashSet<String>) {
        let now = Instant::now();
        let mut removed = Vec::new();
        self.terminals.lock().retain(|terminal_id, terminal| {
            let known = known_terminal_ids.contains(terminal_id);
            if !known {
                removed.push((terminal.has_session(now), terminal.take_all_dialogs()));
            }
            known
        });
        let mut visible_change = false;
        for (had_session, dialogs) in removed {
            visible_change |= had_session || !dialogs.is_empty();
            dialogs.into_iter().for_each(OpenDialog::cancel);
        }
        if visible_change {
            self.bump_state_version();
        }
    }

    /// Open dialogs per terminal id, for [`okena_core::api::StateResponse::claude_dialogs`].
    pub fn dialog_counts(&self) -> HashMap<String, u32> {
        self.terminals
            .lock()
            .iter()
            .filter(|(_, terminal)| !terminal.dialogs.is_empty())
            .map(|(terminal_id, terminal)| {
                let count = u32::try_from(terminal.dialogs.len()).unwrap_or(u32::MAX);
                (terminal_id.clone(), count)
            })
            .collect()
    }

    /// Terminals with a connected `claude`, for
    /// [`okena_core::api::StateResponse::claude_sessions`].
    pub fn session_terminals(&self) -> Vec<String> {
        let now = Instant::now();
        let mut terminal_ids: Vec<String> = self
            .terminals
            .lock()
            .iter()
            .filter(|(_, terminal)| terminal.has_session(now))
            .map(|(terminal_id, _)| terminal_id.clone())
            .collect();
        terminal_ids.sort();
        terminal_ids
    }

    /// Pull requests of the terminals in [`Self::session_terminals`], for
    /// [`okena_core::api::StateResponse::claude_pr_links`]. Reads no files:
    /// hook events and session reads keep them current.
    pub fn session_pr_links(&self) -> HashMap<String, Vec<ApiClaudePrLink>> {
        let now = Instant::now();
        self.terminals
            .lock()
            .iter()
            .filter(|(_, terminal)| terminal.has_session(now))
            .filter_map(|(terminal_id, terminal)| {
                let path = terminal.transcript_path.as_deref()?;
                let links = terminal.scan.links(Path::new(path));
                (!links.is_empty()).then(|| (terminal_id.clone(), links))
            })
            .collect()
    }

    /// Register the dialog a `PermissionRequest` hook reports and wait until a
    /// remote client answers it or it is cancelled. Returns what the hook
    /// prints. Dropping the future removes the dialog.
    pub(crate) async fn permission_request(
        &self,
        request: ClaudeHookRequest,
    ) -> Result<serde_json::Value, ClaudeRemoteError> {
        let input = HookInput::parse(&request.input)?;
        if input.event != HookEvent::PermissionRequest {
            return Err(ClaudeRemoteError::InvalidHookInput(
                "expected a PermissionRequest hook".to_string(),
            ));
        }
        let Some(tool_name) = input.tool_name.clone() else {
            return Err(ClaudeRemoteError::InvalidHookInput(
                "missing tool_name".to_string(),
            ));
        };

        let dialog_id = format!("{}-{}", self.dialog_id_prefix, self.next_id());
        let (respond, answer) = oneshot::channel();
        {
            let mut terminals = self.terminals.lock();
            let terminal = terminals.entry(request.terminal_id.clone()).or_default();
            // Claude waits on this hook, so its dialog is live even when the
            // session's own `SessionStart` has not arrived yet.
            if terminal.accepts(&input) {
                terminal.record_hook(&input);
                terminal.mark_busy();
            }
            terminal.dialogs.push(OpenDialog {
                id: dialog_id.clone(),
                session_id: input.session_id,
                agent_id: input.agent_id,
                tool_name,
                tool_input: input.tool_input,
                permission_suggestions: input.permission_suggestions,
                created_at_ms: now_ms(),
                respond,
            });
        }
        self.bump_state_version();

        let _guard = DialogGuard {
            hub: self,
            terminal_id: request.terminal_id,
            dialog_id,
        };
        // Every removal path sends before dropping the sender; a bare drop
        // would still mean "no remote answer", which is the cancelled output.
        Ok(answer.await.unwrap_or_else(|_| cancelled_output()))
    }

    /// Apply a non-blocking hook event: track busy state, cancel the dialogs
    /// the terminal has resolved, and type the next queued prompt on `Stop`.
    pub(crate) fn hook_event(
        self: &Arc<Self>,
        request: ClaudeHookRequest,
    ) -> Result<(), ClaudeRemoteError> {
        let input = HookInput::parse(&request.input)?;
        let mut cancelled = Vec::new();
        let mut prompt_to_type = None;
        let session_changed;
        let transcript_to_scan;
        {
            let mut terminals = self.terminals.lock();
            let terminal = terminals.entry(request.terminal_id.clone()).or_default();
            // Ends the check of this very prompt, whichever session submits
            // it: a resumed session's may come before its `SessionStart`.
            if let Some(text) = &input.okena_channel_prompt {
                if terminal.channel.delivery() == Delivery::Ignored {
                    log::warn!(
                        "claude remote: {} submitted a channel prompt after it was typed instead",
                        request.terminal_id
                    );
                }
                terminal
                    .channel
                    .submitted(text, input.session_id.as_deref());
            }
            if !terminal.accepts(&input) {
                return Ok(());
            }
            if input.okena_channel_prompt.is_some() {
                terminal.channel.mark_working();
            }
            let had_session = terminal.has_session(Instant::now());
            terminal.record_hook(&input);
            match input.event {
                // Compaction continues the same conversation mid-turn.
                HookEvent::SessionStart if input.source.as_deref() == Some("compact") => {}
                HookEvent::SessionStart => {
                    terminal.busy = Some(false);
                    terminal.turn_started_ms = None;
                    terminal.turn_ended_by_transcript = false;
                    terminal.running_subagents.clear();
                    terminal.drop_undelivered_prompts(true);
                    cancelled = terminal.take_all_dialogs();
                }
                HookEvent::UserPromptSubmit => {
                    terminal.turn_started_ms = Some(now_ms());
                    terminal.busy = Some(true);
                    terminal.turn_ended_by_transcript = false;
                    terminal.typed_prompt = None;
                    cancelled = terminal.take_all_dialogs();
                }
                HookEvent::PreToolUse | HookEvent::PermissionRequest => terminal.mark_busy(),
                HookEvent::PostToolUse | HookEvent::PostToolUseFailure => {
                    terminal.mark_busy();
                    cancelled.extend(terminal.take_matching_dialog(&input));
                }
                // An API error ends the turn with `StopFailure` instead.
                HookEvent::Stop | HookEvent::StopFailure => {
                    (cancelled, prompt_to_type) = terminal.end_turn(self.next_id());
                }
                HookEvent::SessionEnd => {
                    terminal.busy = None;
                    terminal.hooks_attached = false;
                    terminal.session_ended = true;
                    terminal.running_subagents.clear();
                    terminal.channel.detach();
                    terminal.drop_undelivered_prompts(false);
                    cancelled = terminal.take_all_dialogs();
                }
                HookEvent::SubagentStart => terminal.start_subagent(&input),
                HookEvent::SubagentStop => terminal.stop_subagent(&input),
                HookEvent::Other => {}
            }
            session_changed = had_session != terminal.has_session(Instant::now());
            // Claude records a PR after the tool call that touched it.
            let may_add_pr_links = matches!(
                input.event,
                HookEvent::SessionStart
                    | HookEvent::PostToolUse
                    | HookEvent::PostToolUseFailure
                    | HookEvent::Stop
                    | HookEvent::StopFailure
            );
            transcript_to_scan = terminal
                .transcript_path
                .clone()
                .filter(|_| may_add_pr_links);
        }

        if !cancelled.is_empty() || session_changed {
            cancelled.into_iter().for_each(OpenDialog::cancel);
            self.bump_state_version();
        }
        if let Some(path) = transcript_to_scan {
            self.spawn_transcript_scan(request.terminal_id.clone(), path);
        }
        if let Some((prompt, generation)) = prompt_to_type {
            self.spawn_queued_typing(request.terminal_id, prompt, generation);
        }
        Ok(())
    }

    /// Long-poll for prompts to deliver through the pane's MCP channel.
    pub(crate) async fn poll_channel(&self, terminal_id: &str) -> Vec<String> {
        self.poll_channel_for(terminal_id, CHANNEL_POLL_TIMEOUT)
            .await
    }

    async fn poll_channel_for(&self, terminal_id: &str, timeout: Duration) -> Vec<String> {
        let poll_id = self.next_id();
        let (start, attached) = {
            let mut terminals = self.terminals.lock();
            let terminal = terminals.entry(terminal_id.to_string()).or_default();
            let now = Instant::now();
            let had_session = terminal.has_session(now);
            let start = terminal.channel.begin_poll(poll_id, now);
            (start, !had_session)
        };
        if attached {
            self.bump_state_version();
        }
        let mut answer = match start {
            PollStart::Ready(prompts) => return prompts,
            PollStart::Wait(answer) => answer,
        };

        let guard = PollGuard {
            hub: self,
            terminal_id,
            poll_id,
        };
        match tokio::time::timeout(timeout, &mut answer).await {
            Ok(prompts) => prompts.unwrap_or_default(),
            Err(_elapsed) => {
                drop(guard);
                // A prompt pushed just before the guard detached the poll.
                answer.try_recv().unwrap_or_default()
            }
        }
    }

    /// What a remote client shows for the Claude session in a pane.
    /// `probe_foreground` also reports the foreground process of a pane whose
    /// `claude` is not connected; the probe is too costly for polled reads.
    pub(crate) async fn session(
        self: &Arc<Self>,
        terminal_id: &str,
        probe_foreground: bool,
    ) -> Result<ApiClaudeSession, ClaudeRemoteError> {
        let now = Instant::now();
        let (connected, check_liveness, hooks_seen) = {
            let mut terminals = self.terminals.lock();
            match terminals.get_mut(terminal_id) {
                Some(terminal) => {
                    let check_liveness = terminal.needs_liveness_probe(now);
                    if check_liveness {
                        terminal.liveness_probed_at = Some(now);
                    }
                    (
                        terminal.has_session(now),
                        check_liveness,
                        terminal.hooks_seen,
                    )
                }
                None => (false, false, 0),
            }
        };
        // A start-up dialog shows only before `claude` connects.
        let report_foreground = probe_foreground && !connected;
        let probe = report_foreground || check_liveness;
        let mut info = self
            .terminal_info_with(terminal_id, probe, !connected)
            .await?;
        // A dialog left on screen by a `claude` that exited is not live, so a
        // dialog on screen is worth the probe.
        if info.startup_dialog.is_some() && !probe {
            info = self.terminal_info_with(terminal_id, true, true).await?;
        }
        if !runs_claude(&info) {
            info.startup_dialog = None;
            info.startup_text = None;
        }
        if check_liveness && info.shell_idle {
            self.note_claude_gone(terminal_id, hooks_seen);
        }

        let source = self
            .hooked_transcript_source(terminal_id)
            .unwrap_or_else(|| TranscriptSource::from_terminal_info(&info));
        let has_transcript = match &source.path {
            Some(path) => {
                has_transcript_extension(Path::new(&path))
                    && tokio::fs::metadata(&path)
                        .await
                        .is_ok_and(|metadata| metadata.is_file())
            }
            None => false,
        };
        let pr_links = match &source.path {
            Some(path) if has_transcript => {
                self.refresh_transcript_scan(terminal_id, PathBuf::from(path))
                    .await
            }
            _ => Vec::new(),
        };

        let terminals = self.terminals.lock();
        let terminal = terminals.get(terminal_id);
        let now = Instant::now();
        Ok(ApiClaudeSession {
            terminal_id: terminal_id.to_string(),
            session_id: live_session_id(terminal, &info).map(str::to_string),
            has_transcript,
            hooks_attached: terminal.is_some_and(TerminalState::hooks_live),
            channel_attached: terminal.is_some_and(|terminal| terminal.channel.is_attached(now)),
            busy: match terminal {
                Some(terminal) => terminal.busy(now, info.lifecycle),
                None => info.lifecycle.map(lifecycle_is_busy),
            },
            queued_prompts: terminal.map_or(0, |terminal| {
                let queued = terminal.pty_queue.len() + terminal.channel.queued();
                u32::try_from(queued).unwrap_or(u32::MAX)
            }),
            dialogs: terminal.map_or_else(Vec::new, |terminal| {
                terminal.dialogs.iter().map(OpenDialog::to_api).collect()
            }),
            running_subagents: terminal
                .map_or_else(Vec::new, |terminal| terminal.running_subagents.clone()),
            pr_links,
            startup_dialog: info.startup_dialog,
            startup_text: info.startup_text,
            foreground_command: info.foreground_command.filter(|_| report_foreground),
        })
    }

    /// A probe found the pane's shell running nothing, so its hooked `claude`
    /// exited without `SessionEnd` — unless a hook or the channel spoke since
    /// `hooks_seen` was read before the probe.
    fn note_claude_gone(&self, terminal_id: &str, hooks_seen: u64) {
        let cancelled = match self.terminals.lock().get_mut(terminal_id) {
            Some(terminal)
                if terminal.hooks_live()
                    && terminal.hooks_seen == hooks_seen
                    && !terminal.channel.is_attached(Instant::now()) =>
            {
                terminal.mark_gone()
            }
            _ => return,
        };
        cancelled.into_iter().for_each(OpenDialog::cancel);
        self.bump_state_version();
    }

    /// Read the `pr-link` and `turn_duration` records appended to the pane's
    /// transcript since the last read, end a turn Claude recorded as over, and
    /// return its pull requests. A failed read keeps the known ones.
    async fn refresh_transcript_scan(
        self: &Arc<Self>,
        terminal_id: &str,
        path: PathBuf,
    ) -> Vec<ApiClaudePrLink> {
        let from = self
            .terminals
            .lock()
            .get(terminal_id)
            .map_or(0, |terminal| terminal.scan.resume_from(&path));
        let read_path = path.clone();
        let read = tokio::task::spawn_blocking(move || scan_transcript(&read_path, from)).await;

        let (links, visible_change, turn_over) = {
            let mut terminals = self.terminals.lock();
            let terminal = terminals.entry(terminal_id.to_string()).or_default();
            let changed = match read {
                Ok(Ok(read)) => terminal.scan.apply(&path, from, read),
                Ok(Err(error)) => {
                    log::debug!("claude remote: reading the transcript of {terminal_id}: {error}");
                    false
                }
                Err(error) => {
                    log::warn!("claude remote: transcript read of {terminal_id} panicked: {error}");
                    false
                }
            };
            let in_state = terminal.has_session(Instant::now())
                && terminal.transcript_path.as_deref() == path.to_str();
            let turn_over = terminal.turn_recorded_over(&path).then(|| {
                let ended = terminal.end_turn(self.next_id());
                terminal.turn_ended_by_transcript = true;
                ended
            });
            (terminal.scan.links(&path), changed && in_state, turn_over)
        };
        if let Some((cancelled, prompt_to_type)) = turn_over {
            cancelled.into_iter().for_each(OpenDialog::cancel);
            self.bump_state_version();
            if let Some((prompt, generation)) = prompt_to_type {
                self.spawn_queued_typing(terminal_id.to_string(), prompt, generation);
            }
        } else if visible_change {
            self.bump_state_version();
        }
        links
    }

    fn spawn_transcript_scan(self: &Arc<Self>, terminal_id: String, path: String) {
        let hub = Arc::clone(self);
        drop(tokio::spawn(async move {
            hub.refresh_transcript_scan(&terminal_id, PathBuf::from(path))
                .await;
        }));
    }

    /// The session of the pane whose hooks report `session_id` and no
    /// `SessionEnd`. Of several such panes (`claude --resume` in two), the
    /// lowest terminal id.
    pub(crate) async fn session_by_id(
        self: &Arc<Self>,
        session_id: &str,
    ) -> Result<ApiClaudeSession, ClaudeRemoteError> {
        let terminal_id = self
            .terminals
            .lock()
            .iter()
            .filter(|(_, terminal)| {
                !terminal.session_ended
                    && !terminal.gone
                    && terminal.session_id.as_deref() == Some(session_id)
            })
            .map(|(terminal_id, _)| terminal_id.clone())
            .min()
            .ok_or(ClaudeRemoteError::SessionNotFound)?;
        let session = self.session(&terminal_id, false).await?;
        // A new session may have started in the pane meanwhile.
        if session.session_id.as_deref() != Some(session_id) {
            return Err(ClaudeRemoteError::SessionNotFound);
        }
        Ok(session)
    }

    /// Transcript entries after `cursor`, the page before `before` (a page's
    /// `start`), or a first page.
    pub(crate) async fn transcript(
        &self,
        terminal_id: &str,
        cursor: Option<u64>,
        session_id: Option<String>,
        agent_id: Option<String>,
        before: Option<u64>,
    ) -> Result<ApiClaudeTranscriptPage, ClaudeRemoteError> {
        let source = self.transcript_source(terminal_id).await?;
        let Some(path) = source.path else {
            return Err(ClaudeRemoteError::NoTranscript);
        };
        let path = match agent_id {
            None => PathBuf::from(path),
            Some(agent_id) if is_valid_agent_id(&agent_id) => {
                subagent_transcript_path(Path::new(&path), &agent_id)
            }
            Some(_) => return Err(ClaudeRemoteError::NoTranscript),
        };
        // A cursor is only meaningful together with the session it came from.
        let same_session = session_id.is_some() && session_id == source.session_id;
        let resume_from = cursor.filter(|_| same_session);
        // Of another session, `before` gets a first page that resets the client.
        let before = before.filter(|_| same_session);

        let chunk = tokio::task::spawn_blocking(move || match before {
            Some(before) => read_transcript_before(&path, before),
            None => read_transcript(&path, resume_from),
        })
        .await
        .map_err(|error| ClaudeRemoteError::Io(std::io::Error::other(error)))?
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => ClaudeRemoteError::NoTranscript,
            _ => ClaudeRemoteError::Io(error),
        })?;

        Ok(ApiClaudeTranscriptPage {
            session_id: source.session_id,
            entries: chunk.entries,
            cursor: chunk.cursor,
            start: chunk.start,
            reset: chunk.reset,
        })
    }

    /// The subagents Claude recorded for the pane's session, each marked
    /// running while its hooks say so.
    pub(crate) async fn subagents(
        &self,
        terminal_id: &str,
    ) -> Result<ApiClaudeSubagentList, ClaudeRemoteError> {
        let source = self.transcript_source(terminal_id).await?;
        let Some(path) = source.path else {
            return Err(ClaudeRemoteError::NoTranscript);
        };
        let mut subagents = tokio::task::spawn_blocking(move || list_subagents(Path::new(&path)))
            .await
            .map_err(|error| ClaudeRemoteError::Io(std::io::Error::other(error)))?
            .map_err(ClaudeRemoteError::Io)?;

        if let Some(terminal) = self.terminals.lock().get(terminal_id) {
            for subagent in &mut subagents {
                subagent.running = terminal
                    .running_subagents
                    .iter()
                    .any(|running| running.agent_id == subagent.agent_id);
            }
        }
        Ok(ApiClaudeSubagentList {
            session_id: source.session_id,
            subagents,
        })
    }

    async fn transcript_source(
        &self,
        terminal_id: &str,
    ) -> Result<TranscriptSource, ClaudeRemoteError> {
        Ok(match self.hooked_transcript_source(terminal_id) {
            Some(source) => source,
            None => {
                TranscriptSource::from_terminal_info(&self.terminal_info(terminal_id, false).await?)
            }
        })
    }

    /// Deliver a prompt from a remote client: through the channel when it is
    /// attached and `claude` acts on it, else typed into an idle terminal,
    /// else queued for the next `Stop` hook. Slash commands skip the channel,
    /// which Claude does not parse for them. The first channel prompt to an
    /// idle `claude` waits for its `UserPromptSubmit`; without one it is typed
    /// instead, and the channel is skipped until the next session.
    pub(crate) async fn send_prompt(
        self: &Arc<Self>,
        terminal_id: &str,
        text: String,
        expect_session_id: Option<&str>,
    ) -> Result<ApiClaudePromptDelivery, ClaudeRemoteError> {
        if text.trim().is_empty() {
            return Err(ClaudeRemoteError::EmptyPrompt);
        }
        if text.len() > MAX_PROMPT_BYTES {
            return Err(ClaudeRemoteError::PromptTooLong);
        }
        let hooks_seen = self
            .terminals
            .lock()
            .get(terminal_id)
            .map_or(0, |terminal| terminal.hooks_seen);
        let info = self.terminal_info(terminal_id, true).await?;
        if info.shell_idle {
            self.note_claude_gone(terminal_id, hooks_seen);
        }

        let generation = self.next_id();
        let step = {
            let mut terminals = self.terminals.lock();
            let terminal = terminals.entry(terminal_id.to_string()).or_default();
            if let Some(expected) = expect_session_id {
                let current = live_session_id(Some(terminal), &info);
                if current != Some(expected) {
                    return Err(ClaudeRemoteError::SessionMismatch {
                        expected: expected.to_string(),
                        current: current.map(str::to_string),
                    });
                }
            }
            let now = Instant::now();
            let route = terminal.channel_route(&text, now, &info);
            if !matches!(route, ChannelRoute::Skip)
                && terminal.channel.queued() >= MAX_QUEUED_PROMPTS
            {
                return Err(ClaudeRemoteError::QueueFull);
            }
            match route {
                ChannelRoute::Push => {
                    terminal.channel.push(text, now);
                    return Ok(ApiClaudePromptDelivery::Channel);
                }
                ChannelRoute::Check => PromptStep::Check {
                    confirmed: terminal.channel.push_checked(
                        text.clone(),
                        generation,
                        live_session_id(Some(terminal), &info).map(str::to_string),
                        now,
                    ),
                    text,
                },
                ChannelRoute::Skip => {
                    PromptStep::Pty(terminal.route_to_pty(&info, text, generation, now)?)
                }
            }
        };
        let (confirmed, text) = match step {
            PromptStep::Check { confirmed, text } => (confirmed, text),
            PromptStep::Pty(route) => {
                return self.deliver_by_pty(terminal_id, route, generation).await;
            }
        };

        // A dropped request must not leave the check, which keeps the pane
        // busy, unresolved.
        let hub = Arc::clone(self);
        let terminal_id = terminal_id.to_string();
        tokio::spawn(async move {
            hub.finish_channel_check(&terminal_id, text, generation, confirmed)
                .await
        })
        .await
        .map_err(|error| ClaudeRemoteError::Io(std::io::Error::other(error)))?
    }

    /// Wait for `claude` to submit the prompt the channel handed it; without
    /// that, type it.
    async fn finish_channel_check(
        self: &Arc<Self>,
        terminal_id: &str,
        text: String,
        generation: u64,
        mut confirmed: oneshot::Receiver<()>,
    ) -> Result<ApiClaudePromptDelivery, ClaudeRemoteError> {
        match tokio::time::timeout(CHANNEL_CHECK_TIMEOUT, &mut confirmed).await {
            Ok(Ok(())) => return Ok(ApiClaudePromptDelivery::Channel),
            // The session the prompt was for ended.
            Ok(Err(_)) => return Err(ClaudeRemoteError::NoClaudeSession),
            Err(_elapsed) => {}
        }
        // Probed while the check still stands, so a session change meanwhile
        // cancels or binds it; giving up, the session check and claiming the
        // pane then happen under one lock.
        let info = self.terminal_info(terminal_id, true).await;
        let route = {
            let mut terminals = self.terminals.lock();
            let given_up = terminals
                .get_mut(terminal_id)
                .and_then(|terminal| terminal.channel.give_up(generation));
            let Some(session) = given_up else {
                // Confirmed or cancelled after the wait ran out.
                return match confirmed.try_recv() {
                    Ok(()) => Ok(ApiClaudePromptDelivery::Channel),
                    Err(_) => Err(ClaudeRemoteError::NoClaudeSession),
                };
            };
            let info = info?;
            let terminal = terminals.entry(terminal_id.to_string()).or_default();
            if session.is_some() && live_session_id(Some(terminal), &info) != session.as_deref() {
                return Err(ClaudeRemoteError::NoClaudeSession);
            }
            log::warn!(
                "claude remote: {terminal_id} did not submit a channel prompt within {}s; typing it",
                CHANNEL_CHECK_TIMEOUT.as_secs()
            );
            terminal.route_to_pty(&info, text, generation, Instant::now())?
        };
        self.deliver_by_pty(terminal_id, route, generation).await
    }

    async fn deliver_by_pty(
        self: &Arc<Self>,
        terminal_id: &str,
        route: PtyRoute,
        generation: u64,
    ) -> Result<ApiClaudePromptDelivery, ClaudeRemoteError> {
        let PtyRoute::Type(text) = route else {
            return Ok(ApiClaudePromptDelivery::Queued);
        };
        self.spawn_typing(terminal_id.to_string(), text, generation)
            .await
            .map_err(|error| ClaudeRemoteError::Io(std::io::Error::other(error)))??;
        Ok(ApiClaudePromptDelivery::Pty)
    }

    /// Answer an open dialog with a remote client's decision.
    pub(crate) fn decide(
        &self,
        terminal_id: &str,
        dialog_id: &str,
        decision: &ApiClaudeDecision,
    ) -> Result<(), ClaudeRemoteError> {
        let dialog = self
            .terminals
            .lock()
            .get_mut(terminal_id)
            .and_then(|terminal| terminal.take_dialog(dialog_id))
            .ok_or(ClaudeRemoteError::DialogNotFound)?;
        self.bump_state_version();

        let output = decided_output(decision, &dialog.tool_input, &dialog.permission_suggestions);
        dialog
            .respond
            .send(output)
            .map_err(|_| ClaudeRemoteError::DialogNotFound)
    }

    fn hooked_transcript_source(&self, terminal_id: &str) -> Option<TranscriptSource> {
        let terminals = self.terminals.lock();
        let terminal = terminals.get(terminal_id)?;
        let path = terminal.transcript_path.clone()?;
        Some(TranscriptSource {
            session_id: terminal.session_id.clone(),
            path: Some(path),
        })
    }

    /// `probe_foreground` only before typing into the pane: the probe is too
    /// costly for the reads clients poll.
    async fn terminal_info(
        &self,
        terminal_id: &str,
        probe_foreground: bool,
    ) -> Result<ClaudeTerminalInfo, ClaudeRemoteError> {
        self.terminal_info_with(terminal_id, probe_foreground, false)
            .await
    }

    async fn terminal_info_with(
        &self,
        terminal_id: &str,
        probe_foreground: bool,
        read_screen: bool,
    ) -> Result<ClaudeTerminalInfo, ClaudeRemoteError> {
        let result = self
            .run(RemoteCommand::ClaudeTerminalInfo {
                terminal_id: terminal_id.to_string(),
                probe_foreground,
                read_screen,
            })
            .await?;
        match result {
            CommandResult::Ok(Some(value)) => serde_json::from_value(value).map_err(|error| {
                ClaudeRemoteError::Daemon(format!("invalid terminal info: {error}"))
            }),
            // The daemon refuses this only for a terminal it does not know.
            CommandResult::Err(message) => Err(ClaudeRemoteError::TerminalNotFound(message)),
            _ => Err(ClaudeRemoteError::Daemon(
                "unexpected terminal info reply".to_string(),
            )),
        }
    }

    /// Paste and submit `text` in a task of its own, so a client that goes
    /// away mid-way cannot leave a paste without its Enter.
    fn spawn_typing(
        self: &Arc<Self>,
        terminal_id: String,
        text: String,
        generation: u64,
    ) -> tokio::task::JoinHandle<Result<(), ClaudeRemoteError>> {
        let hub = Arc::clone(self);
        tokio::spawn(async move { hub.type_prompt(&terminal_id, &text, generation).await })
    }

    /// Type the prompt queued for the turn that just ended, unless `claude` has
    /// left the pane: then every queued prompt is dropped.
    fn spawn_queued_typing(self: &Arc<Self>, terminal_id: String, text: String, generation: u64) {
        let hub = Arc::clone(self);
        // Nobody waits for the result; `type_prompt` logs a failure itself.
        drop(tokio::spawn(async move {
            let claude_running = hub
                .terminal_info(&terminal_id, true)
                .await
                .is_ok_and(|info| runs_claude(&info));
            if claude_running {
                let _logged = hub.type_prompt(&terminal_id, &text, generation).await;
            } else {
                log::warn!(
                    "claude remote: {terminal_id} no longer runs claude; dropping its queued prompts"
                );
                hub.drop_queued_prompts(&terminal_id, generation);
            }
        }));
    }

    async fn type_prompt(
        &self,
        terminal_id: &str,
        text: &str,
        generation: u64,
    ) -> Result<(), ClaudeRemoteError> {
        let result = self.type_into_pty(terminal_id, text).await;
        if let Err(error) = &result {
            log::warn!("claude remote: typing a prompt into {terminal_id} failed: {error:?}");
            self.clear_typed_prompt(terminal_id, generation);
        }
        result
    }

    fn drop_queued_prompts(&self, terminal_id: &str, generation: u64) {
        self.clear_typed_prompt(terminal_id, generation);
        if let Some(terminal) = self.terminals.lock().get_mut(terminal_id) {
            terminal.pty_queue.clear();
        }
    }

    fn clear_typed_prompt(&self, terminal_id: &str, generation: u64) {
        if let Some(terminal) = self.terminals.lock().get_mut(terminal_id)
            && terminal
                .typed_prompt
                .as_ref()
                .is_some_and(|typed| typed.generation == generation)
        {
            terminal.typed_prompt = None;
        }
    }

    async fn type_into_pty(&self, terminal_id: &str, text: &str) -> Result<(), ClaudeRemoteError> {
        expect_ok(
            self.run(RemoteCommand::PastePath {
                terminal_id: terminal_id.to_string(),
                text: text.to_string(),
            })
            .await?,
        )?;
        tokio::time::sleep(ENTER_DELAY).await;
        expect_ok(
            self.run(RemoteCommand::Action(ActionRequest::SendSpecialKey {
                terminal_id: terminal_id.to_string(),
                key: SpecialKey::Enter,
            }))
            .await?,
        )
    }

    async fn run(&self, command: RemoteCommand) -> Result<CommandResult, ClaudeRemoteError> {
        let (reply, result) = oneshot::channel();
        self.bridge_tx
            .send(BridgeMessage {
                command,
                reply: Some(reply),
            })
            .await
            .map_err(|_| ClaudeRemoteError::BridgeUnavailable)?;
        result
            .await
            .map_err(|_| ClaudeRemoteError::BridgeUnavailable)
    }

    fn remove_dialog(&self, terminal_id: &str, dialog_id: &str) {
        let removed = self
            .terminals
            .lock()
            .get_mut(terminal_id)
            .and_then(|terminal| terminal.take_dialog(dialog_id));
        if removed.is_some() {
            self.bump_state_version();
        }
    }

    fn end_channel_poll(&self, terminal_id: &str, poll_id: u64) {
        if let Some(terminal) = self.terminals.lock().get_mut(terminal_id) {
            terminal.channel.end_poll(poll_id, Instant::now());
        }
    }

    fn bump_state_version(&self) {
        self.state_version.send_modify(|version| *version += 1);
    }

    fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }
}

impl TranscriptSource {
    fn from_terminal_info(info: &ClaudeTerminalInfo) -> Self {
        Self {
            session_id: info
                .session
                .as_ref()
                .map(|session| session.session_id.clone()),
            path: info
                .session
                .as_ref()
                .and_then(|session| session.transcript_path.clone())
                .filter(|path| is_valid_transcript_path(path)),
        }
    }
}

/// The session `claude` runs in a pane: the hooks' unless it ended, else the
/// one the daemon recorded, when no hook has reported (as after a daemon
/// restart).
fn live_session_id<'a>(
    terminal: Option<&'a TerminalState>,
    info: &'a ClaudeTerminalInfo,
) -> Option<&'a str> {
    match terminal {
        Some(terminal) if terminal.session_id.is_some() => terminal
            .session_id
            .as_deref()
            .filter(|_| !terminal.session_ended && !terminal.gone),
        _ => info
            .session
            .as_ref()
            .map(|session| session.session_id.as_str()),
    }
}

/// Removes a dialog whose hook stopped waiting (request dropped).
struct DialogGuard<'a> {
    hub: &'a ClaudeRemoteHub,
    terminal_id: String,
    dialog_id: String,
}

impl Drop for DialogGuard<'_> {
    fn drop(&mut self) {
        self.hub.remove_dialog(&self.terminal_id, &self.dialog_id);
    }
}

/// Detaches a channel poll that returned or was dropped.
struct PollGuard<'a> {
    hub: &'a ClaudeRemoteHub,
    terminal_id: &'a str,
    poll_id: u64,
}

impl Drop for PollGuard<'_> {
    fn drop(&mut self) {
        self.hub.end_channel_poll(self.terminal_id, self.poll_id);
    }
}

fn is_slash_command(prompt: &str) -> bool {
    prompt.trim_start().starts_with('/')
}

fn runs_claude(info: &ClaudeTerminalInfo) -> bool {
    info.foreground_command.as_deref() == Some(CLAUDE_COMMAND)
}

/// Whether the input a `PostToolUse` of `tool_name` reports is the call a
/// dialog asked about. Claude Code reports two tools with an input other than
/// the one it asked permission for: an answered `AskUserQuestion` carries its
/// `answers` (and `annotations`) beside the `questions`, and `ExitPlanMode`
/// runs with an empty input. Those two match on that shape; every other tool
/// matches only on an equal input.
///
/// Remaining gap: a call answered remotely loses its dialog before it runs
/// (`decide`), so its `PostToolUse` finds no exact dialog and may release
/// another open dialog of the same agent and tool that matches this way (two
/// pending `ExitPlanMode`s, or `AskUserQuestion`s with the same questions).
/// Pairing by `tool_use_id` would close it, but `PermissionRequest` does not
/// carry one.
fn same_call(tool_name: &str, requested: &serde_json::Value, ran: &serde_json::Value) -> bool {
    if requested == ran {
        return true;
    }
    match (tool_name, requested.as_object(), ran.as_object()) {
        ("ExitPlanMode", _, Some(ran)) => ran.is_empty(),
        ("AskUserQuestion", Some(requested), Some(ran)) => requested
            .iter()
            .all(|(key, value)| ran.get(key) == Some(value)),
        _ => false,
    }
}

/// `value` with every string longer than [`MAX_DIALOG_STRING_BYTES`] cut and
/// marked.
fn truncate_long_strings(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::String(text) if text.len() > MAX_DIALOG_STRING_BYTES => {
            let kept = &text[..text.floor_char_boundary(MAX_DIALOG_STRING_BYTES)];
            serde_json::Value::String(format!("{kept}{TRUNCATION_MARK}"))
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(truncate_long_strings).collect())
        }
        serde_json::Value::Object(fields) => serde_json::Value::Object(
            fields
                .iter()
                .map(|(key, field)| (key.clone(), truncate_long_strings(field)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn lifecycle_is_busy(lifecycle: AgentLifecycle) -> bool {
    match lifecycle {
        AgentLifecycle::Working | AgentLifecycle::Blocked => true,
        AgentLifecycle::Done
        | AgentLifecycle::Idle
        | AgentLifecycle::Error
        | AgentLifecycle::Unknown => false,
    }
}

fn expect_ok(result: CommandResult) -> Result<(), ClaudeRemoteError> {
    match result {
        CommandResult::Err(message) => Err(ClaudeRemoteError::Daemon(message)),
        CommandResult::Ok(_) | CommandResult::OkBytes(_) | CommandResult::OkSnapshot { .. } => {
            Ok(())
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::bridge_channel;
    use okena_core::claude_remote::ApiClaudeStartupDialog;
    use serde_json::json;
    use std::collections::BTreeMap;
    use tokio::sync::mpsc;

    /// A hub whose daemon answers `ClaudeTerminalInfo` with `info` and records
    /// every PTY write as `"paste <terminal> <text>"` / `"enter <terminal>"`.
    /// It does not know terminal `gone`, and pasting into `broken` fails.
    fn hub_with_daemon(
        info: ClaudeTerminalInfo,
    ) -> (
        Arc<ClaudeRemoteHub>,
        watch::Receiver<u64>,
        mpsc::UnboundedReceiver<String>,
    ) {
        let (hub, version, pty, _daemon) = hub_with_changing_daemon(info);
        (hub, version, pty)
    }

    /// The fake daemon's answer, changeable mid-test, and how often it probed
    /// a pane's foreground.
    struct FakeDaemon {
        info: Mutex<ClaudeTerminalInfo>,
        probes: AtomicU64,
    }

    /// [`hub_with_daemon`], with the daemon exposed. Like the real daemon, it
    /// reports `foreground_command` only when asked to probe.
    fn hub_with_changing_daemon(
        info: ClaudeTerminalInfo,
    ) -> (
        Arc<ClaudeRemoteHub>,
        watch::Receiver<u64>,
        mpsc::UnboundedReceiver<String>,
        Arc<FakeDaemon>,
    ) {
        let (bridge_tx, bridge_rx) = bridge_channel();
        let (version_tx, version_rx) = watch::channel(0);
        let hub = ClaudeRemoteHub::new(bridge_tx, Arc::new(version_tx));
        let (pty_tx, pty_rx) = mpsc::unbounded_channel();
        let daemon = Arc::new(FakeDaemon {
            info: Mutex::new(info),
            probes: AtomicU64::new(0),
        });
        let fake = Arc::clone(&daemon);
        tokio::spawn(async move {
            while let Ok(message) = bridge_rx.recv().await {
                let result = match message.command {
                    RemoteCommand::ClaudeTerminalInfo { terminal_id, .. }
                        if terminal_id == "gone" =>
                    {
                        CommandResult::Err("terminal not found: gone".to_string())
                    }
                    RemoteCommand::ClaudeTerminalInfo {
                        probe_foreground,
                        read_screen,
                        ..
                    } => {
                        let mut info = fake.info.lock().clone();
                        if probe_foreground {
                            fake.probes.fetch_add(1, Ordering::Relaxed);
                        } else {
                            info.foreground_command = None;
                            info.shell_idle = false;
                        }
                        if !read_screen {
                            info.startup_dialog = None;
                            info.startup_text = None;
                        }
                        CommandResult::Ok(Some(
                            serde_json::to_value(&info).expect("serializable info"),
                        ))
                    }
                    RemoteCommand::PastePath { terminal_id, .. } if terminal_id == "broken" => {
                        CommandResult::Err("terminal not found: broken".to_string())
                    }
                    RemoteCommand::PastePath { terminal_id, text } => {
                        let _ = pty_tx.send(format!("paste {terminal_id} {text}"));
                        CommandResult::Ok(None)
                    }
                    RemoteCommand::Action(ActionRequest::SendSpecialKey {
                        terminal_id,
                        key: SpecialKey::Enter,
                    }) => {
                        let _ = pty_tx.send(format!("enter {terminal_id}"));
                        CommandResult::Ok(None)
                    }
                    other => CommandResult::Err(format!("unexpected command {other:?}")),
                };
                if let Some(reply) = message.reply {
                    let _ = reply.send(result);
                }
            }
        });
        (hub, version_rx, pty_rx, daemon)
    }

    /// `claude` runs in the pane; the daemon has no agent status for it.
    fn claude_in_pane() -> ClaudeTerminalInfo {
        ClaudeTerminalInfo {
            foreground_command: Some(CLAUDE_COMMAND.to_string()),
            ..ClaudeTerminalInfo::default()
        }
    }

    fn shell_in_pane() -> ClaudeTerminalInfo {
        ClaudeTerminalInfo {
            foreground_command: Some("bash".to_string()),
            ..ClaudeTerminalInfo::default()
        }
    }

    fn hook(terminal_id: &str, input: serde_json::Value) -> ClaudeHookRequest {
        ClaudeHookRequest {
            terminal_id: terminal_id.to_string(),
            input,
        }
    }

    fn transcript_path(session: &str) -> String {
        let prefix = if cfg!(windows) { "C:/" } else { "/" };
        format!("{prefix}home/u/.claude/projects/p/{session}.jsonl")
    }

    fn event(name: &str) -> serde_json::Value {
        json!({
            "hook_event_name": name,
            "session_id": "s1",
            "transcript_path": transcript_path("s1")
        })
    }

    /// The `UserPromptSubmit` of a prompt `claude` got through Okena's channel.
    fn channel_prompt_event(text: &str) -> serde_json::Value {
        let mut input = event("UserPromptSubmit");
        input["prompt"] = json!(format!(
            "<channel source=\"okena-remote\">\n{text}\n</channel>"
        ));
        input
    }

    /// A channel `claude` is known to act on.
    fn confirm_channel(hub: &Arc<ClaudeRemoteHub>, terminal_id: &str) {
        hub.hook_event(hook(terminal_id, channel_prompt_event("earlier")))
            .expect("valid event");
    }

    fn tool_event(name: &str, tool_name: &str, tool_input: serde_json::Value) -> serde_json::Value {
        let mut input = event(name);
        input["tool_name"] = json!(tool_name);
        input["tool_input"] = tool_input;
        input
    }

    fn permission(tool_name: &str, tool_input: serde_json::Value) -> serde_json::Value {
        let mut input = tool_event("PermissionRequest", tool_name, tool_input);
        input["permission_suggestions"] = json!([{"type": "addRules", "rules": [{"toolName": tool_name}], "behavior": "allow", "destination": "localSettings"}]);
        input
    }

    /// Start a `PermissionRequest` long-poll and wait until its dialog is open.
    async fn open_dialog(
        hub: &Arc<ClaudeRemoteHub>,
        terminal_id: &str,
        input: serde_json::Value,
    ) -> (
        String,
        tokio::task::JoinHandle<Result<serde_json::Value, ClaudeRemoteError>>,
    ) {
        let known = dialog_ids(hub, terminal_id);
        let waiting = tokio::spawn({
            let hub = Arc::clone(hub);
            let request = hook(terminal_id, input);
            async move { hub.permission_request(request).await }
        });
        for _ in 0..200 {
            if let Some(id) = dialog_ids(hub, terminal_id)
                .into_iter()
                .find(|id| !known.contains(id))
            {
                return (id, waiting);
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!("dialog never opened");
    }

    fn dialog_ids(hub: &ClaudeRemoteHub, terminal_id: &str) -> Vec<String> {
        hub.terminals
            .lock()
            .get(terminal_id)
            .map(|terminal| {
                terminal
                    .dialogs
                    .iter()
                    .map(|dialog| dialog.id.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    async fn answer_of(
        waiting: tokio::task::JoinHandle<Result<serde_json::Value, ClaudeRemoteError>>,
    ) -> serde_json::Value {
        tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .expect("hook answered")
            .expect("task finished")
            .expect("valid request")
    }

    #[tokio::test]
    async fn decision_answers_the_hook_long_poll() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        let ask_input = json!({"questions": [{"question": "Which color?", "options": [{"label": "Red"}, {"label": "Blue"}]}]});
        let cases = [
            (
                ApiClaudeDecision::Allow { always: false },
                json!({"behavior": "allow", "updatedInput": ask_input}),
            ),
            (
                ApiClaudeDecision::Allow { always: true },
                json!({"behavior": "allow", "updatedInput": ask_input, "updatedPermissions": [
                    {"type": "addRules", "rules": [{"toolName": "AskUserQuestion"}], "behavior": "allow", "destination": "session"}
                ]}),
            ),
            (
                ApiClaudeDecision::Deny { message: None },
                json!({"behavior": "deny", "message": "Denied from Okena remote"}),
            ),
            (
                ApiClaudeDecision::Answer {
                    answers: BTreeMap::from([("Which color?".to_string(), "Blue".to_string())]),
                },
                json!({"behavior": "allow", "updatedInput": {
                    "questions": [{"question": "Which color?", "options": [{"label": "Red"}, {"label": "Blue"}]}],
                    "answers": {"Which color?": "Blue"}
                }}),
            ),
        ];

        for (decision, expected) in cases {
            let (dialog_id, waiting) =
                open_dialog(&hub, "t1", permission("AskUserQuestion", ask_input.clone())).await;
            hub.decide("t1", &dialog_id, &decision)
                .expect("dialog open");

            assert_eq!(
                answer_of(waiting).await,
                json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": expected}})
            );
            assert!(hub.dialog_counts().is_empty());
        }
    }

    #[tokio::test]
    async fn deciding_an_unknown_dialog_is_not_found() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        assert!(matches!(
            hub.decide("t1", "42", &ApiClaudeDecision::Allow { always: false }),
            Err(ClaudeRemoteError::DialogNotFound)
        ));
    }

    #[tokio::test]
    async fn post_tool_use_cancels_only_the_matching_dialog() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        let (_ls_id, ls) =
            open_dialog(&hub, "t1", permission("Bash", json!({"command": "ls"}))).await;
        let (_rm_id, _rm) =
            open_dialog(&hub, "t1", permission("Bash", json!({"command": "rm x"}))).await;

        hub.hook_event(hook(
            "t1",
            tool_event("PostToolUse", "Bash", json!({"command": "pwd"})),
        ))
        .expect("valid event");
        assert_eq!(hub.dialog_counts(), HashMap::from([("t1".to_string(), 2)]));

        hub.hook_event(hook(
            "t1",
            tool_event("PostToolUse", "Bash", json!({"command": "ls"})),
        ))
        .expect("valid event");
        assert_eq!(answer_of(ls).await, json!({}));
        assert_eq!(hub.dialog_counts(), HashMap::from([("t1".to_string(), 1)]));
    }

    #[tokio::test]
    async fn post_tool_use_cancels_a_dialog_whose_input_claude_completed() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        let questions =
            json!([{"question": "Which?", "options": [{"label": "A"}, {"label": "B"}]}]);
        let (_, asked) = open_dialog(
            &hub,
            "t1",
            permission("AskUserQuestion", json!({"questions": questions})),
        )
        .await;
        let (_, other) = open_dialog(
            &hub,
            "t1",
            permission(
                "AskUserQuestion",
                json!({"questions": [{"question": "Other?"}]}),
            ),
        )
        .await;
        let (_, plan) = open_dialog(
            &hub,
            "t1",
            permission("ExitPlanMode", json!({"plan": "1. Do it"})),
        )
        .await;
        assert_eq!(hub.dialog_counts(), HashMap::from([("t1".to_string(), 3)]));

        // Answered in the terminal: Claude adds the answers to the input.
        hub.hook_event(hook(
            "t1",
            tool_event(
                "PostToolUse",
                "AskUserQuestion",
                json!({"questions": questions, "answers": {"Which?": "A"}, "annotations": {}}),
            ),
        ))
        .expect("valid event");
        assert_eq!(answer_of(asked).await, json!({}));
        assert_eq!(hub.dialog_counts(), HashMap::from([("t1".to_string(), 2)]));

        // A changed field is another call.
        hub.hook_event(hook(
            "t1",
            tool_event(
                "PostToolUse",
                "ExitPlanMode",
                json!({"plan": "2. Something else"}),
            ),
        ))
        .expect("valid event");
        assert_eq!(hub.dialog_counts(), HashMap::from([("t1".to_string(), 2)]));

        // The plan approved in the terminal runs with an empty input.
        hub.hook_event(hook(
            "t1",
            tool_event("PostToolUse", "ExitPlanMode", json!({})),
        ))
        .expect("valid event");
        assert_eq!(answer_of(plan).await, json!({}));
        assert_eq!(hub.dialog_counts(), HashMap::from([("t1".to_string(), 1)]));
        other.abort();
    }

    #[tokio::test]
    async fn post_tool_use_prefers_the_dialog_with_the_exact_input() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        let (_, plain) =
            open_dialog(&hub, "t1", permission("Bash", json!({"command": "ls"}))).await;
        let (_, background) = open_dialog(
            &hub,
            "t1",
            permission("Bash", json!({"command": "ls", "run_in_background": true})),
        )
        .await;

        hub.hook_event(hook(
            "t1",
            tool_event(
                "PostToolUse",
                "Bash",
                json!({"command": "ls", "run_in_background": true}),
            ),
        ))
        .expect("valid event");
        assert_eq!(answer_of(background).await, json!({}));
        assert_eq!(hub.dialog_counts(), HashMap::from([("t1".to_string(), 1)]));
        plain.abort();
    }

    #[tokio::test]
    async fn post_tool_use_matches_loosely_only_for_the_tools_that_need_it() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        let (_, mcp) = open_dialog(
            &hub,
            "t1",
            permission("mcp__db__query", json!({"sql": "select 1"})),
        )
        .await;
        let (_, bash) = open_dialog(&hub, "t1", permission("Bash", json!({"command": "ls"}))).await;

        // A call that ran without a dialog (allowed earlier) with an empty
        // input, or with fields added, is another call.
        hub.hook_event(hook(
            "t1",
            tool_event("PostToolUse", "mcp__db__query", json!({})),
        ))
        .expect("valid event");
        hub.hook_event(hook(
            "t1",
            tool_event(
                "PostToolUse",
                "Bash",
                json!({"command": "ls", "run_in_background": true}),
            ),
        ))
        .expect("valid event");
        assert_eq!(hub.dialog_counts(), HashMap::from([("t1".to_string(), 2)]));
        mcp.abort();
        bash.abort();
    }

    #[tokio::test]
    async fn post_tool_use_of_another_agent_leaves_the_dialog() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        let questions = json!([{"question": "Which?"}]);
        let (_, main) = open_dialog(
            &hub,
            "t1",
            permission("AskUserQuestion", json!({"questions": questions})),
        )
        .await;
        let mut subagent_permission =
            permission("AskUserQuestion", json!({"questions": questions}));
        subagent_permission["agent_id"] = json!("a9eb272c70f1f2ec7");
        let (_, sub) = open_dialog(&hub, "t1", subagent_permission).await;

        // The subagent's answered call releases only the subagent's dialog.
        let mut ran = tool_event(
            "PostToolUse",
            "AskUserQuestion",
            json!({"questions": questions, "answers": {"Which?": "A"}}),
        );
        ran["agent_id"] = json!("a9eb272c70f1f2ec7");
        hub.hook_event(hook("t1", ran)).expect("valid event");
        assert_eq!(answer_of(sub).await, json!({}));
        assert_eq!(hub.dialog_counts(), HashMap::from([("t1".to_string(), 1)]));
        main.abort();
    }

    #[tokio::test]
    async fn stop_cancels_every_dialog_of_the_terminal() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        let (_, first) =
            open_dialog(&hub, "t1", permission("Bash", json!({"command": "ls"}))).await;
        let (_, second) =
            open_dialog(&hub, "t1", permission("Write", json!({"file_path": "/a"}))).await;
        let (_, other) =
            open_dialog(&hub, "t2", permission("Bash", json!({"command": "ls"}))).await;
        assert_eq!(
            hub.dialog_counts(),
            HashMap::from([("t1".to_string(), 2), ("t2".to_string(), 1)])
        );

        hub.hook_event(hook("t1", event("Stop")))
            .expect("valid event");

        assert_eq!(answer_of(first).await, json!({}));
        assert_eq!(answer_of(second).await, json!({}));
        assert_eq!(hub.dialog_counts(), HashMap::from([("t2".to_string(), 1)]));
        other.abort();
    }

    #[tokio::test]
    async fn dropping_the_hook_request_removes_its_dialog() {
        let (hub, version, _pty) = hub_with_daemon(claude_in_pane());
        let (_, waiting) =
            open_dialog(&hub, "t1", permission("Bash", json!({"command": "ls"}))).await;
        assert_eq!(hub.dialog_counts(), HashMap::from([("t1".to_string(), 1)]));
        let opened_version = *version.borrow();

        waiting.abort();
        let _ = waiting.await;

        assert!(hub.dialog_counts().is_empty());
        assert!(*version.borrow() > opened_version);
    }

    #[tokio::test]
    async fn permission_request_records_the_session() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        let (_, _waiting) =
            open_dialog(&hub, "t1", permission("Bash", json!({"command": "ls"}))).await;

        let session = hub.session("t1", false).await.expect("session");
        assert_eq!(session.session_id.as_deref(), Some("s1"));
        assert!(session.hooks_attached);
        assert_eq!(session.busy, Some(true));
        assert_eq!(session.dialogs.len(), 1);
        assert_eq!(session.dialogs[0].tool_name, "Bash");
        assert_eq!(session.dialogs[0].permission_suggestions.len(), 1);
    }

    #[tokio::test]
    async fn a_startup_dialog_shows_until_claude_connects() {
        let (hub, _version, _pty) = hub_with_daemon(ClaudeTerminalInfo {
            startup_dialog: Some(ApiClaudeStartupDialog::Channels),
            startup_text: Some("WARNING: Loading development channels [1. … | 2. Exit]".into()),
            ..claude_in_pane()
        });
        let session = hub.session("t1", false).await.expect("session");
        assert_eq!(
            session.startup_dialog,
            Some(ApiClaudeStartupDialog::Channels)
        );
        assert_eq!(
            session.startup_text.as_deref(),
            Some("WARNING: Loading development channels [1. … | 2. Exit]")
        );

        hub.hook_event(hook(
            "t1",
            json!({"hook_event_name": "SessionStart", "session_id": "s1"}),
        ))
        .expect("hook accepted");
        let session = hub.session("t1", false).await.expect("session");
        assert_eq!(session.startup_dialog, None);
        assert_eq!(session.startup_text, None);
    }

    #[tokio::test]
    async fn a_dialog_left_on_screen_after_claude_exited_is_not_live() {
        let (hub, _version, _pty) = hub_with_daemon(ClaudeTerminalInfo {
            startup_dialog: Some(ApiClaudeStartupDialog::Trust),
            startup_text: Some("Accessing workspace: [No, exit | Yes, I trust this folder]".into()),
            ..shell_in_pane()
        });
        let session = hub.session("t1", false).await.expect("session");
        assert_eq!(session.startup_dialog, None);
        assert_eq!(session.startup_text, None);
        assert_eq!(session.foreground_command, None);
        let session = hub.session("t1", true).await.expect("session");
        assert_eq!(session.foreground_command.as_deref(), Some("bash"));
    }

    async fn wait_for_channel(hub: &ClaudeRemoteHub, terminal_id: &str) {
        for _ in 0..200 {
            let attached = hub
                .terminals
                .lock()
                .get(terminal_id)
                .is_some_and(|terminal| terminal.channel.is_attached(Instant::now()));
            if attached {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// Polls the channel of `t1` once and, like a `claude` that acts on the
    /// channel, submits what it got.
    fn submitting_claude(hub: &Arc<ClaudeRemoteHub>) -> tokio::task::JoinHandle<Vec<String>> {
        let hub = Arc::clone(hub);
        tokio::spawn(async move {
            let prompts = hub.poll_channel_for("t1", Duration::from_secs(5)).await;
            for prompt in &prompts {
                hub.hook_event(hook("t1", channel_prompt_event(prompt)))
                    .expect("valid event");
            }
            prompts
        })
    }

    #[tokio::test]
    async fn prompt_goes_to_the_attached_channel() {
        let (hub, _version, mut pty) = hub_with_daemon(claude_in_pane());
        let claude = submitting_claude(&hub);
        wait_for_channel(&hub, "t1").await;

        let delivery = hub.send_prompt("t1", "hello".into(), None).await;

        assert_eq!(
            delivery.expect("delivered"),
            ApiClaudePromptDelivery::Channel
        );
        assert_eq!(
            claude.await.expect("poll finished"),
            vec!["hello".to_string()]
        );
        assert!(pty.try_recv().is_err());

        // Known to work now, so a busy claude gets the next one too.
        let delivery = hub.send_prompt("t1", "next".into(), None).await;
        assert_eq!(
            delivery.expect("delivered"),
            ApiClaudePromptDelivery::Channel
        );
        assert_eq!(hub.poll_channel("t1").await, vec!["next".to_string()]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_channel_prompt_claude_ignores_is_typed() {
        let (hub, _version, mut pty) = hub_with_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("SessionStart")))
            .expect("valid event");
        // Takes the prompt and drops it, as claude without channels does.
        let ignoring = tokio::spawn({
            let hub = Arc::clone(&hub);
            async move { hub.poll_channel_for("t1", Duration::from_secs(60)).await }
        });
        wait_for_channel(&hub, "t1").await;

        let delivery = hub.send_prompt("t1", "hello".into(), None).await;

        assert_eq!(delivery.expect("delivered"), ApiClaudePromptDelivery::Pty);
        assert_eq!(ignoring.await.expect("polled"), vec!["hello".to_string()]);
        assert_eq!(pty.recv().await.as_deref(), Some("paste t1 hello"));
        assert_eq!(pty.recv().await.as_deref(), Some("enter t1"));

        // The channel is skipped for the rest of the session, without a wait.
        for name in ["UserPromptSubmit", "Stop"] {
            hub.hook_event(hook("t1", event(name)))
                .expect("valid event");
        }
        let started = tokio::time::Instant::now();
        let delivery = hub.send_prompt("t1", "again".into(), None).await;
        assert_eq!(delivery.expect("delivered"), ApiClaudePromptDelivery::Pty);
        assert!(started.elapsed() < CHANNEL_CHECK_TIMEOUT);
        assert_eq!(queued_prompts(&hub, "t1"), (0, 0));

        // A new session gets the channel tried again.
        for name in ["UserPromptSubmit", "Stop", "SessionStart"] {
            hub.hook_event(hook("t1", event(name)))
                .expect("valid event");
        }
        let claude = submitting_claude(&hub);
        let delivery = hub.send_prompt("t1", "third".into(), None).await;
        assert_eq!(
            delivery.expect("delivered"),
            ApiClaudePromptDelivery::Channel
        );
        assert_eq!(claude.await.expect("polled"), vec!["third".to_string()]);
    }

    #[tokio::test(start_paused = true)]
    async fn an_unpolled_channel_prompt_is_taken_back_and_typed_after_a_dropped_request() {
        let (hub, _version, mut pty) = hub_with_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("SessionStart")))
            .expect("valid event");
        // Attached for the grace period after the poll; nothing polls again.
        assert!(
            hub.poll_channel_for("t1", Duration::from_millis(1))
                .await
                .is_empty()
        );
        let request = tokio::spawn({
            let hub = Arc::clone(&hub);
            async move { hub.send_prompt("t1", "hello".into(), None).await }
        });
        tokio::time::timeout(Duration::from_secs(1), async {
            while queued_prompts(&hub, "t1") != (0, 1) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("pushed to the channel");
        request.abort();

        let typed = tokio::time::timeout(2 * CHANNEL_CHECK_TIMEOUT, async {
            (pty.recv().await, pty.recv().await)
        })
        .await
        .expect("typed after the check ran out");
        assert_eq!(
            (typed.0.as_deref(), typed.1.as_deref()),
            (Some("paste t1 hello"), Some("enter t1"))
        );
        // A later poll does not hand it over a second time.
        assert_eq!(queued_prompts(&hub, "t1"), (0, 0));
    }

    /// Starts a channel check of `text` on `t1`, which nothing polls.
    async fn start_check(
        hub: &Arc<ClaudeRemoteHub>,
        text: &str,
    ) -> tokio::task::JoinHandle<Result<ApiClaudePromptDelivery, ClaudeRemoteError>> {
        assert!(
            hub.poll_channel_for("t1", Duration::from_millis(1))
                .await
                .is_empty()
        );
        let request = tokio::spawn({
            let hub = Arc::clone(hub);
            let text = text.to_string();
            async move { hub.send_prompt("t1", text, None).await }
        });
        tokio::time::timeout(Duration::from_secs(1), async {
            while queued_prompts(hub, "t1") != (0, 1) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("pushed to the channel");
        request
    }

    #[tokio::test(start_paused = true)]
    async fn a_check_ends_with_its_session_and_types_nothing() {
        for (name, session) in [("SessionStart", "s2"), ("SessionEnd", "s1")] {
            let (hub, _version, mut pty) = hub_with_daemon(claude_in_pane());
            hub.hook_event(hook("t1", event("SessionStart")))
                .expect("valid event");
            let request = start_check(&hub, "for s1").await;

            let mut ended = event(name);
            ended["session_id"] = json!(session);
            hub.hook_event(hook("t1", ended)).expect("valid event");

            let delivery = request.await.expect("request finished");
            assert!(
                matches!(delivery, Err(ClaudeRemoteError::NoClaudeSession)),
                "{name}: {delivery:?}"
            );
            assert!(pty.try_recv().is_err(), "{name}");
            let channel = hub.terminals.lock()["t1"].channel.delivery();
            assert_eq!(channel, Delivery::Unverified, "{name}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_check_before_the_first_hook_survives_that_sessions_start() {
        let (hub, _version, _pty) = hub_with_daemon(claude_running());
        let request = start_check(&hub, "first").await;

        // The new claude's own hooks, after the channel attached.
        hub.hook_event(hook("t1", event("SessionStart")))
            .expect("valid event");
        hub.hook_event(hook("t1", channel_prompt_event("first")))
            .expect("valid event");

        let delivery = request.await.expect("request finished");
        assert_eq!(
            delivery.expect("delivered"),
            ApiClaudePromptDelivery::Channel
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_stale_sessions_hook_does_not_confirm_the_channel() {
        let (hub, _version, mut pty) = hub_with_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("SessionStart")))
            .expect("valid event");
        let mut ended = event("SessionEnd");
        ended["session_id"] = json!("s1");
        hub.hook_event(hook("t1", ended)).expect("valid event");
        let mut started = event("SessionStart");
        started["session_id"] = json!("s2");
        hub.hook_event(hook("t1", started)).expect("valid event");
        let request = start_check(&hub, "for s2").await;

        // A late hook of the ended session's channel prompt.
        hub.hook_event(hook("t1", channel_prompt_event("old")))
            .expect("valid event");

        let delivery = request.await.expect("request finished");
        assert_eq!(delivery.expect("delivered"), ApiClaudePromptDelivery::Pty);
        assert_eq!(pty.recv().await.as_deref(), Some("paste t1 for s2"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_resumed_sessions_prompt_confirms_before_its_session_start() {
        let (hub, _version, mut pty) = hub_with_daemon(claude_in_pane());
        for name in ["SessionStart", "SessionEnd"] {
            hub.hook_event(hook("t1", event(name)))
                .expect("valid event");
        }
        let request = start_check(&hub, "go on").await;

        // `claude --resume s1`: its submit overtakes its `SessionStart`.
        hub.hook_event(hook("t1", channel_prompt_event("go on")))
            .expect("valid event");
        let mut resumed = event("SessionStart");
        resumed["source"] = json!("resume");
        hub.hook_event(hook("t1", resumed)).expect("valid event");

        let delivery = request.await.expect("request finished");
        assert_eq!(
            delivery.expect("delivered"),
            ApiClaudePromptDelivery::Channel
        );
        assert!(pty.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn another_prompts_submit_does_not_end_a_check() {
        let (hub, _version, mut pty) = hub_with_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("SessionStart")))
            .expect("valid event");
        let request = start_check(&hub, "mine").await;

        hub.hook_event(hook("t1", channel_prompt_event("someone else's")))
            .expect("valid event");

        // This prompt was never taken; it waits for the other one's turn.
        let delivery = request.await.expect("request finished");
        assert_eq!(delivery.expect("accepted"), ApiClaudePromptDelivery::Queued);
        assert_eq!(queued_prompts(&hub, "t1"), (1, 0));
        assert!(pty.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_check_after_a_gone_session_belongs_to_the_next_one() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("SessionStart")))
            .expect("valid event");
        // Killed without `SessionEnd`; a new claude's channel attaches first.
        let _cancelled = hub
            .terminals
            .lock()
            .get_mut("t1")
            .expect("known")
            .mark_gone();
        let request = start_check(&hub, "first").await;

        let mut started = event("SessionStart");
        started["session_id"] = json!("s2");
        hub.hook_event(hook("t1", started)).expect("valid event");
        // Not polled yet: the prompt stays queued for the new session.
        assert_eq!(queued_prompts(&hub, "t1"), (0, 1));
        assert_eq!(hub.poll_channel("t1").await, vec!["first".to_string()]);
        let mut submitted = channel_prompt_event("first");
        submitted["session_id"] = json!("s2");
        hub.hook_event(hook("t1", submitted)).expect("valid event");

        let delivery = request.await.expect("request finished");
        assert_eq!(
            delivery.expect("delivered"),
            ApiClaudePromptDelivery::Channel
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_wrapper_gets_one_untried_channel_prompt_at_a_time() {
        let wrapped = ClaudeTerminalInfo {
            foreground_command: Some("node".to_string()),
            lifecycle: Some(AgentLifecycle::Idle),
            ..ClaudeTerminalInfo::default()
        };
        let (hub, _version, _pty) = hub_with_daemon(wrapped);
        let _request = start_check(&hub, "first").await;

        let second = hub.send_prompt("t1", "second".into(), None).await;

        assert!(matches!(second, Err(ClaudeRemoteError::NoClaudeSession)));
        assert_eq!(queued_prompts(&hub, "t1"), (0, 1));
    }

    #[tokio::test(start_paused = true)]
    async fn a_check_binds_to_the_first_session_any_hook_reports() {
        for first in ["Stop", "SessionStart", "PermissionRequest"] {
            let (hub, _version, mut pty) = hub_with_daemon(claude_running());
            let request = start_check(&hub, "first").await;

            if first == "PermissionRequest" {
                let _dialog =
                    open_dialog(&hub, "t1", permission("Bash", json!({"command": "ls"}))).await;
            } else {
                let mut adopted = event(first);
                if first == "SessionStart" {
                    adopted["source"] = json!("compact");
                }
                hub.hook_event(hook("t1", adopted)).expect("valid event");
            }
            let mut cleared = event("SessionStart");
            cleared["session_id"] = json!("s2");
            cleared["source"] = json!("clear");
            hub.hook_event(hook("t1", cleared)).expect("valid event");

            let delivery = request.await.expect("request finished");
            assert!(
                matches!(delivery, Err(ClaudeRemoteError::NoClaudeSession)),
                "{first}: {delivery:?}"
            );
            assert!(pty.try_recv().is_err(), "{first}");
            assert_eq!(queued_prompts(&hub, "t1"), (0, 0), "{first}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_old_sessions_submit_of_the_same_text_does_not_end_a_check() {
        let (hub, _version, mut pty) = hub_with_daemon(claude_in_pane());
        for name in ["SessionStart", "SessionEnd"] {
            hub.hook_event(hook("t1", event(name)))
                .expect("valid event");
        }
        let mut started = event("SessionStart");
        started["session_id"] = json!("s2");
        hub.hook_event(hook("t1", started)).expect("valid event");
        let request = start_check(&hub, "continue").await;

        // s1's own "continue", delayed.
        hub.hook_event(hook("t1", channel_prompt_event("continue")))
            .expect("valid event");

        let delivery = request.await.expect("request finished");
        assert_eq!(delivery.expect("delivered"), ApiClaudePromptDelivery::Pty);
        assert_eq!(pty.recv().await.as_deref(), Some("paste t1 continue"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_stop_before_the_checks_submit_still_types_the_queue() {
        let (hub, _version, mut pty) = hub_with_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("SessionStart")))
            .expect("valid event");
        let request = start_check(&hub, "first").await;
        let queued = hub.send_prompt("t1", "second".into(), None).await;
        assert_eq!(queued.expect("accepted"), ApiClaudePromptDelivery::Queued);

        // The check's turn: its `Stop` overtakes its submit.
        hub.hook_event(hook("t1", event("Stop")))
            .expect("valid event");
        hub.hook_event(hook("t1", channel_prompt_event("first")))
            .expect("valid event");

        assert_eq!(pty.recv().await.as_deref(), Some("paste t1 second"));
        let delivery = request.await.expect("request finished");
        assert_eq!(
            delivery.expect("delivered"),
            ApiClaudePromptDelivery::Channel
        );
    }

    #[tokio::test]
    async fn a_busy_claude_behind_a_wrapper_gets_an_untried_channel_prompt() {
        let wrapped = ClaudeTerminalInfo {
            foreground_command: Some("node".to_string()),
            ..ClaudeTerminalInfo::default()
        };
        let (hub, _version, _pty) = hub_with_daemon(wrapped);
        hub.hook_event(hook("t1", event("UserPromptSubmit")))
            .expect("valid event");
        assert!(
            hub.poll_channel_for("t1", Duration::from_millis(1))
                .await
                .is_empty()
        );

        // Nothing can be typed into it, so the channel is its only way in.
        let delivery = hub.send_prompt("t1", "later".into(), None).await;

        assert_eq!(
            delivery.expect("accepted"),
            ApiClaudePromptDelivery::Channel
        );
    }

    #[tokio::test]
    async fn a_busy_claude_gets_an_untried_channel_prompt_queued() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("UserPromptSubmit")))
            .expect("valid event");
        assert!(
            hub.poll_channel_for("t1", Duration::from_millis(1))
                .await
                .is_empty()
        );

        // A busy claude submits a channel prompt only after the turn, too
        // late to confirm the channel.
        let delivery = hub.send_prompt("t1", "later".into(), None).await;

        assert_eq!(delivery.expect("accepted"), ApiClaudePromptDelivery::Queued);
        assert_eq!(queued_prompts(&hub, "t1"), (1, 0));
    }

    #[tokio::test]
    async fn slash_command_is_typed_even_with_the_channel_attached() {
        let (hub, _version, mut pty) = hub_with_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("SessionStart")))
            .expect("valid event");
        let poll = tokio::spawn({
            let hub = Arc::clone(&hub);
            async move { hub.poll_channel_for("t1", Duration::from_millis(50)).await }
        });
        wait_for_channel(&hub, "t1").await;

        let delivery = hub.send_prompt("t1", "/compact".into(), None).await;

        assert_eq!(delivery.expect("delivered"), ApiClaudePromptDelivery::Pty);
        assert_eq!(pty.recv().await.as_deref(), Some("paste t1 /compact"));
        assert_eq!(pty.recv().await.as_deref(), Some("enter t1"));
        assert!(poll.await.expect("poll finished").is_empty());
    }

    #[tokio::test]
    async fn timed_out_poll_returns_empty_and_keeps_the_channel_attached() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        confirm_channel(&hub, "t1");
        let prompts = hub.poll_channel_for("t1", Duration::from_millis(10)).await;
        assert!(prompts.is_empty());

        let delivery = hub.send_prompt("t1", "later".into(), None).await;
        assert_eq!(
            delivery.expect("delivered"),
            ApiClaudePromptDelivery::Channel
        );
        assert_eq!(hub.poll_channel("t1").await, vec!["later".to_string()]);
    }

    #[tokio::test]
    async fn idle_prompt_is_typed_and_the_next_one_waits_for_stop() {
        let (hub, _version, mut pty) = hub_with_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("SessionStart")))
            .expect("valid event");

        let first = hub.send_prompt("t1", "first".into(), None).await;
        assert_eq!(first.expect("delivered"), ApiClaudePromptDelivery::Pty);
        assert_eq!(pty.recv().await.as_deref(), Some("paste t1 first"));
        assert_eq!(pty.recv().await.as_deref(), Some("enter t1"));

        let second = hub.send_prompt("t1", "second".into(), None).await;
        let third = hub.send_prompt("t1", "third".into(), None).await;
        assert_eq!(second.expect("accepted"), ApiClaudePromptDelivery::Queued);
        assert_eq!(third.expect("accepted"), ApiClaudePromptDelivery::Queued);
        assert_eq!(
            hub.session("t1", false)
                .await
                .expect("session")
                .queued_prompts,
            2
        );

        hub.hook_event(hook("t1", event("UserPromptSubmit")))
            .expect("valid event");
        hub.hook_event(hook("t1", event("Stop")))
            .expect("valid event");
        assert_eq!(pty.recv().await.as_deref(), Some("paste t1 second"));
        assert_eq!(pty.recv().await.as_deref(), Some("enter t1"));
        assert_eq!(
            hub.session("t1", false)
                .await
                .expect("session")
                .queued_prompts,
            1
        );

        hub.hook_event(hook("t1", event("Stop")))
            .expect("valid event");
        assert_eq!(pty.recv().await.as_deref(), Some("paste t1 third"));
        assert_eq!(pty.recv().await.as_deref(), Some("enter t1"));
    }

    #[tokio::test]
    async fn without_hooks_the_daemon_lifecycle_decides() {
        let (idle_hub, _version, mut pty) = hub_with_daemon(ClaudeTerminalInfo {
            lifecycle: Some(AgentLifecycle::Done),
            ..claude_in_pane()
        });
        let delivery = idle_hub.send_prompt("t1", "go".into(), None).await;
        assert_eq!(delivery.expect("delivered"), ApiClaudePromptDelivery::Pty);
        assert_eq!(pty.recv().await.as_deref(), Some("paste t1 go"));

        let (busy_hub, _version, mut pty) = hub_with_daemon(ClaudeTerminalInfo {
            lifecycle: Some(AgentLifecycle::Working),
            ..claude_in_pane()
        });
        let delivery = busy_hub.send_prompt("t1", "go".into(), None).await;
        assert!(matches!(delivery, Err(ClaudeRemoteError::Busy)));
        assert!(pty.try_recv().is_err());
    }

    #[tokio::test]
    async fn busy_after_session_end_is_refused() {
        let (hub, _version, _pty) = hub_with_daemon(ClaudeTerminalInfo {
            lifecycle: Some(AgentLifecycle::Blocked),
            ..claude_in_pane()
        });
        hub.hook_event(hook("t1", event("UserPromptSubmit")))
            .expect("valid event");
        hub.hook_event(hook("t1", event("SessionEnd")))
            .expect("valid event");

        let delivery = hub.send_prompt("t1", "go".into(), None).await;
        assert!(matches!(delivery, Err(ClaudeRemoteError::Busy)));
    }

    #[tokio::test]
    async fn a_prompt_for_another_session_is_refused() {
        let (hub, _version, mut pty) = hub_with_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("SessionStart")))
            .expect("valid event");

        let delivery = hub.send_prompt("t1", "go".into(), Some("s1")).await;
        assert_eq!(delivery.expect("delivered"), ApiClaudePromptDelivery::Pty);
        assert_eq!(pty.recv().await.as_deref(), Some("paste t1 go"));
        assert_eq!(pty.recv().await.as_deref(), Some("enter t1"));

        let mut next = event("SessionStart");
        next["session_id"] = json!("s2");
        hub.hook_event(hook("t1", next)).expect("valid event");
        let delivery = hub.send_prompt("t1", "go".into(), Some("s1")).await;
        assert!(matches!(
            delivery,
            Err(ClaudeRemoteError::SessionMismatch { expected, current })
                if expected == "s1" && current.as_deref() == Some("s2")
        ));
        assert!(pty.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_prompt_for_an_ended_session_is_refused() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("SessionStart")))
            .expect("valid event");
        hub.hook_event(hook("t1", event("SessionEnd")))
            .expect("valid event");

        let delivery = hub.send_prompt("t1", "go".into(), Some("s1")).await;
        assert!(matches!(
            delivery,
            Err(ClaudeRemoteError::SessionMismatch { current: None, .. })
        ));
    }

    #[tokio::test]
    async fn an_ended_session_is_not_the_panes_until_resumed() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("SessionStart")))
            .expect("valid event");
        hub.hook_event(hook("t1", event("SessionEnd")))
            .expect("valid event");
        let session = hub.session("t1", false).await.expect("session");
        assert_eq!(session.session_id, None);

        let mut resume = event("SessionStart");
        resume["source"] = json!("resume");
        hub.hook_event(hook("t1", resume)).expect("valid event");
        let session = hub.session("t1", false).await.expect("session");
        assert_eq!(session.session_id.as_deref(), Some("s1"));
        let delivery = hub.send_prompt("t1", "go".into(), Some("s1")).await;
        assert_eq!(delivery.expect("delivered"), ApiClaudePromptDelivery::Pty);
    }

    #[tokio::test]
    async fn before_any_hook_the_daemon_recorded_session_is_the_panes() {
        const RECORDED: &str = "00000000-0000-4000-8000-000000000001";
        let (hub, _version, _pty) = hub_with_daemon(ClaudeTerminalInfo {
            session: Some(okena_core::agent_session::AgentSession {
                agent: "claude".to_string(),
                session_id: RECORDED.to_string(),
                transcript_path: None,
            }),
            ..claude_running()
        });

        let delivery = hub.send_prompt("t1", "go".into(), Some("s1")).await;
        assert!(matches!(
            delivery,
            Err(ClaudeRemoteError::SessionMismatch { current, .. })
                if current.as_deref() == Some(RECORDED)
        ));
        let delivery = hub.send_prompt("t1", "go".into(), Some(RECORDED)).await;
        assert_eq!(delivery.expect("delivered"), ApiClaudePromptDelivery::Pty);
    }

    #[tokio::test]
    async fn a_mismatch_pushes_nothing_to_the_channel() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("SessionStart")))
            .expect("valid event");
        let poll = tokio::spawn({
            let hub = Arc::clone(&hub);
            async move { hub.poll_channel_for("t1", Duration::from_millis(50)).await }
        });
        wait_for_channel(&hub, "t1").await;

        let delivery = hub.send_prompt("t1", "go".into(), Some("s2")).await;
        assert!(matches!(
            delivery,
            Err(ClaudeRemoteError::SessionMismatch { .. })
        ));
        assert!(poll.await.expect("poll finished").is_empty());
    }

    #[tokio::test]
    async fn a_live_session_is_found_by_its_id() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("SessionStart")))
            .expect("valid event");

        let session = hub.session_by_id("s1").await.expect("session");
        assert_eq!(session.terminal_id, "t1");
        assert_eq!(session.session_id.as_deref(), Some("s1"));
        assert!(matches!(
            hub.session_by_id("s2").await,
            Err(ClaudeRemoteError::SessionNotFound)
        ));

        hub.hook_event(hook("t1", event("SessionEnd")))
            .expect("valid event");
        assert!(matches!(
            hub.session_by_id("s1").await,
            Err(ClaudeRemoteError::SessionNotFound)
        ));
    }

    #[tokio::test]
    async fn blank_prompt_is_rejected() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        let delivery = hub.send_prompt("t1", " \n".into(), None).await;
        assert!(matches!(delivery, Err(ClaudeRemoteError::EmptyPrompt)));
    }

    #[tokio::test]
    async fn transcript_follows_the_hook_reported_path() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("s1.jsonl");
        std::fs::write(
            &path,
            format!(
                "{}\n",
                json!({"type": "assistant", "uuid": "a1", "message": {"content": [{"type": "text", "text": "hi"}]}})
            ),
        )
        .expect("write transcript");
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        let mut start = event("SessionStart");
        start["transcript_path"] = json!(path.to_string_lossy());
        hub.hook_event(hook("t1", start)).expect("valid event");

        let page = hub
            .transcript("t1", None, None, None, None)
            .await
            .expect("page");
        assert!(page.reset);
        assert_eq!(page.session_id.as_deref(), Some("s1"));
        assert_eq!(page.entries.len(), 1);

        let next = hub
            .transcript("t1", Some(page.cursor), Some("s1".into()), None, None)
            .await
            .expect("page");
        assert!(!next.reset);
        assert!(next.entries.is_empty());

        let without_session = hub
            .transcript("t1", Some(page.cursor), None, None, None)
            .await
            .expect("page");
        assert!(without_session.reset);
        assert_eq!(without_session.entries.len(), 1);

        let other_session = hub
            .transcript("t1", Some(page.cursor), Some("s0".into()), None, None)
            .await
            .expect("page");
        assert!(other_session.reset);
        assert_eq!(other_session.entries.len(), 1);

        // The page starts at the transcript's beginning: nothing older.
        assert_eq!(page.start, 0);
        let older = hub
            .transcript("t1", None, Some("s1".into()), None, Some(page.start))
            .await
            .expect("page");
        assert!(!older.reset);
        assert!(older.entries.is_empty());
        assert_eq!(older.start, 0);

        let older_of_another_session = hub
            .transcript("t1", None, Some("s0".into()), None, Some(page.start))
            .await
            .expect("page");
        assert!(older_of_another_session.reset);
        assert_eq!(older_of_another_session.entries.len(), 1);

        assert!(
            hub.session("t1", false)
                .await
                .expect("session")
                .has_transcript
        );
    }

    #[tokio::test]
    async fn stop_failure_ends_the_turn_and_types_the_queued_prompt() {
        let (hub, _version, mut pty) = hub_with_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("UserPromptSubmit")))
            .expect("valid event");
        let queued = hub.send_prompt("t1", "later".into(), None).await;
        assert_eq!(queued.expect("accepted"), ApiClaudePromptDelivery::Queued);

        hub.hook_event(hook("t1", event("StopFailure")))
            .expect("valid event");

        assert_eq!(pty.recv().await.as_deref(), Some("paste t1 later"));
        assert_eq!(pty.recv().await.as_deref(), Some("enter t1"));
    }

    #[tokio::test]
    async fn a_turn_end_in_the_transcript_ends_an_interrupted_turn() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("s1.jsonl");
        std::fs::write(&path, "").expect("write transcript");
        let append_turn_end = |timestamp: &str| {
            use std::io::Write as _;
            let line = json!({
                "type": "system",
                "subtype": "turn_duration",
                "timestamp": timestamp,
            });
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .expect("open transcript");
            writeln!(file, "{line}").expect("append");
        };
        let (hub, _version, mut pty) = hub_with_daemon(claude_in_pane());
        let mut start = event("SessionStart");
        start["transcript_path"] = json!(path.to_string_lossy());
        hub.hook_event(hook("t1", start)).expect("valid event");
        hub.hook_event(hook("t1", event("UserPromptSubmit")))
            .expect("valid event");
        let queued = hub.send_prompt("t1", "later".into(), None).await;
        assert_eq!(queued.expect("accepted"), ApiClaudePromptDelivery::Queued);

        // The end of an earlier turn says nothing about this one.
        append_turn_end("2000-01-01T00:00:00.000Z");
        let session = hub.session("t1", false).await.expect("session");
        assert_eq!(session.busy, Some(true));
        assert!(pty.try_recv().is_err());

        // An interrupt fires no `Stop`, but Claude records the turn's end.
        append_turn_end("2999-01-01T00:00:00.000Z");
        let session = hub.session("t1", false).await.expect("session");
        assert_eq!(pty.recv().await.as_deref(), Some("paste t1 later"));
        assert_eq!(pty.recv().await.as_deref(), Some("enter t1"));
        assert_eq!(session.queued_prompts, 0);

        // A late `Stop` of the ended turn types nothing more.
        let queued = hub.send_prompt("t1", "after".into(), None).await;
        assert_eq!(queued.expect("accepted"), ApiClaudePromptDelivery::Queued);
        hub.hook_event(hook("t1", event("Stop")))
            .expect("valid event");
        tokio::task::yield_now().await;
        assert!(pty.try_recv().is_err());
        hub.hook_event(hook("t1", event("UserPromptSubmit")))
            .expect("valid event");
        hub.hook_event(hook("t1", event("Stop")))
            .expect("valid event");
        assert_eq!(pty.recv().await.as_deref(), Some("paste t1 after"));
    }

    #[tokio::test]
    async fn a_turn_without_a_prompt_ignores_the_previous_turn_end() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("s1.jsonl");
        std::fs::write(&path, "").expect("write transcript");
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        let mut start = event("SessionStart");
        start["transcript_path"] = json!(path.to_string_lossy());
        hub.hook_event(hook("t1", start)).expect("valid event");
        hub.hook_event(hook("t1", event("UserPromptSubmit")))
            .expect("valid event");
        hub.hook_event(hook("t1", event("Stop")))
            .expect("valid event");
        let ended =
            chrono::DateTime::from_timestamp_millis(i64::try_from(now_ms()).expect("ms fit i64"))
                .expect("valid time");
        let line = json!({
            "type": "system",
            "subtype": "turn_duration",
            "timestamp": ended.to_rfc3339(),
        });
        std::fs::write(&path, format!("{line}\n")).expect("write transcript");
        tokio::time::sleep(Duration::from_millis(5)).await;

        // A turn Claude starts on its own (a background task's notification)
        // has no `UserPromptSubmit`.
        hub.hook_event(hook("t1", event("PreToolUse")))
            .expect("valid event");
        let session = hub.session("t1", false).await.expect("session");
        assert_eq!(session.busy, Some(true));
    }

    #[tokio::test]
    async fn a_hooked_claude_gone_from_the_foreground_is_disconnected() {
        let (hub, version, _pty, daemon) = hub_with_changing_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("UserPromptSubmit")))
            .expect("valid event");
        let (_, waiting) =
            open_dialog(&hub, "t1", permission("Bash", json!({"command": "ls"}))).await;
        let session = hub.session("t1", false).await.expect("session");
        assert!(session.hooks_attached);
        assert_eq!(
            daemon.probes.load(Ordering::SeqCst),
            1,
            "a hooked pane is probed"
        );

        let probe_again = || {
            hub.terminals
                .lock()
                .get_mut("t1")
                .expect("terminal")
                .liveness_probed_at = None;
        };
        // No foreground command alone is no proof: the probe may have failed,
        // or the shell was replaced by `exec claude`.
        daemon.info.lock().foreground_command = None;
        probe_again();
        let session = hub.session("t1", false).await.expect("session");
        assert!(session.hooks_attached, "an unsure probe keeps the session");

        // Killed: no `SessionEnd`, the shell is back at its prompt.
        daemon.info.lock().shell_idle = true;
        let session = hub.session("t1", false).await.expect("session");
        assert!(session.hooks_attached, "probed at most every 5 s");

        probe_again();
        let before = *version.borrow();
        let session = hub.session("t1", false).await.expect("session");
        assert!(!session.hooks_attached);
        assert_eq!(session.session_id, None);
        assert_eq!(session.busy, None);
        assert!(session.dialogs.is_empty());
        assert!(hub.session_terminals().is_empty());
        assert!(*version.borrow() > before);
        assert_eq!(answer_of(waiting).await, json!({}));

        // A hook of the same session proves it alive after all.
        hub.hook_event(hook("t1", event("Stop")))
            .expect("valid event");
        assert_eq!(hub.session_terminals(), vec!["t1".to_string()]);
    }

    #[tokio::test]
    async fn a_prompt_to_a_pane_whose_claude_is_gone_disconnects_it() {
        let (hub, _version, mut pty, daemon) =
            hub_with_changing_daemon(ClaudeTerminalInfo::default());
        hub.hook_event(hook("t1", event("SessionStart")))
            .expect("valid event");

        // Unsure probe: refused, but the session stays.
        let delivery = hub.send_prompt("t1", "hello".into(), None).await;
        assert!(matches!(delivery, Err(ClaudeRemoteError::NoClaudeSession)));
        assert_eq!(hub.session_terminals(), vec!["t1".to_string()]);

        // The shell runs nothing.
        daemon.info.lock().shell_idle = true;
        let delivery = hub.send_prompt("t1", "hello".into(), None).await;
        assert!(matches!(delivery, Err(ClaudeRemoteError::NoClaudeSession)));
        assert!(pty.try_recv().is_err());
        assert!(hub.session_terminals().is_empty());
        assert!(matches!(
            hub.session_by_id("s1").await,
            Err(ClaudeRemoteError::SessionNotFound)
        ));
    }

    #[tokio::test]
    async fn pr_links_reach_the_session_and_the_state() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("s1.jsonl");
        let pr_link = |number: u64, timestamp: &str| {
            format!(
                "{}\n",
                json!({
                    "type": "pr-link",
                    "sessionId": "s1",
                    "prNumber": number,
                    "prUrl": format!("https://github.com/acme/widgets/pull/{number}"),
                    "prRepository": "acme/widgets",
                    "timestamp": timestamp,
                })
            )
        };
        std::fs::write(
            &path,
            pr_link(1, "2026-01-01T10:00:00Z") + &pr_link(1, "2026-01-01T11:00:00Z"),
        )
        .expect("write transcript");
        let (hub, version, _pty) = hub_with_daemon(claude_in_pane());
        let mut start = event("SessionStart");
        start["transcript_path"] = json!(path.to_string_lossy());
        hub.hook_event(hook("t1", start)).expect("valid event");

        let session = hub.session("t1", false).await.expect("session");
        assert_eq!(
            serde_json::to_value(&session.pr_links).expect("json"),
            json!([{
                "number": 1,
                "url": "https://github.com/acme/widgets/pull/1",
                "repository": "acme/widgets",
                "last_seen_at": "2026-01-01T11:00:00Z",
            }])
        );
        assert_eq!(hub.session_pr_links()["t1"], session.pr_links);

        let before = *version.borrow();
        let mut transcript = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open transcript");
        std::io::Write::write_all(
            &mut transcript,
            pr_link(2, "2026-01-01T12:00:00Z").as_bytes(),
        )
        .expect("append");
        hub.hook_event(hook("t1", event("Stop")))
            .expect("valid event");
        let deadline = Instant::now() + Duration::from_secs(5);
        while hub.session_pr_links()["t1"].len() < 2 {
            assert!(
                Instant::now() < deadline,
                "Stop did not rescan the transcript"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(hub.session_pr_links()["t1"][0].number, 2);
        assert!(*version.borrow() > before);

        hub.hook_event(hook("t1", event("SessionEnd")))
            .expect("valid event");
        assert!(hub.session_pr_links().is_empty());
    }

    #[tokio::test]
    async fn subagents_are_listed_read_and_tracked_by_their_hooks() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("s1.jsonl");
        std::fs::write(&path, "").expect("write transcript");
        let subagents = directory.path().join("s1").join("subagents");
        std::fs::create_dir_all(&subagents).expect("subagents dir");
        std::fs::write(
            subagents.join("agent-a1.jsonl"),
            format!(
                "{}\n",
                json!({"type": "assistant", "uuid": "x1", "message": {"content": [{"type": "text", "text": "found it"}]}})
            ),
        )
        .expect("write subagent transcript");
        std::fs::write(
            subagents.join("agent-a1.meta.json"),
            json!({"agentType": "Explore", "description": "Find callers", "toolUseId": "toolu_1"})
                .to_string(),
        )
        .expect("write meta");
        // An older Claude Code wrote no metadata.
        std::fs::write(subagents.join("agent-b2.jsonl"), "").expect("write subagent transcript");

        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        let mut start = event("SessionStart");
        start["transcript_path"] = json!(path.to_string_lossy());
        hub.hook_event(hook("t1", start)).expect("valid event");
        let mut subagent_start = event("SubagentStart");
        subagent_start["agent_id"] = json!("a1");
        subagent_start["agent_type"] = json!("Explore");
        hub.hook_event(hook("t1", subagent_start))
            .expect("valid event");

        assert_eq!(
            hub.session("t1", false)
                .await
                .expect("session")
                .running_subagents,
            vec![ApiClaudeRunningSubagent {
                agent_id: "a1".into(),
                agent_type: "Explore".into(),
            }]
        );
        let mut listed = hub.subagents("t1").await.expect("list").subagents;
        listed.sort_by(|a, b| a.agent_id.cmp(&b.agent_id));
        assert_eq!(
            listed,
            vec![
                okena_core::claude_remote::ApiClaudeSubagent {
                    agent_id: "a1".into(),
                    tool_use_id: Some("toolu_1".into()),
                    agent_type: Some("Explore".into()),
                    description: Some("Find callers".into()),
                    running: true,
                },
                okena_core::claude_remote::ApiClaudeSubagent {
                    agent_id: "b2".into(),
                    tool_use_id: None,
                    agent_type: None,
                    description: None,
                    running: false,
                },
            ]
        );
        let page = hub
            .transcript("t1", None, None, Some("a1".into()), None)
            .await
            .expect("subagent page");
        assert_eq!(page.entries.len(), 1);
        assert!(matches!(
            hub.transcript("t1", None, None, Some("../s1".into()), None)
                .await,
            Err(ClaudeRemoteError::NoTranscript)
        ));

        let mut subagent_stop = event("SubagentStop");
        subagent_stop["agent_id"] = json!("a1");
        hub.hook_event(hook("t1", subagent_stop))
            .expect("valid event");
        assert!(
            hub.session("t1", false)
                .await
                .expect("session")
                .running_subagents
                .is_empty()
        );

        let mut late_start = event("SubagentStart");
        late_start["agent_id"] = json!("a1");
        hub.hook_event(hook("t1", late_start)).expect("valid event");
        assert!(
            hub.session("t1", false)
                .await
                .expect("session")
                .running_subagents
                .is_empty(),
            "a start reported after its stop stays stopped"
        );
    }

    #[tokio::test]
    async fn transcript_without_a_source_is_not_found() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        assert!(matches!(
            hub.transcript("t1", None, None, None, None).await,
            Err(ClaudeRemoteError::NoTranscript)
        ));
    }

    fn claude_running() -> ClaudeTerminalInfo {
        ClaudeTerminalInfo {
            lifecycle: Some(AgentLifecycle::Idle),
            ..claude_in_pane()
        }
    }

    fn queued_prompts(hub: &ClaudeRemoteHub, terminal_id: &str) -> (usize, usize) {
        hub.terminals
            .lock()
            .get(terminal_id)
            .map_or((0, 0), |terminal| {
                (terminal.pty_queue.len(), terminal.channel.queued())
            })
    }

    #[tokio::test]
    async fn turn_and_session_boundaries_cancel_every_dialog() {
        for name in ["UserPromptSubmit", "SessionStart", "SessionEnd"] {
            let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
            let (_, waiting) =
                open_dialog(&hub, "t1", permission("Bash", json!({"command": "ls"}))).await;

            hub.hook_event(hook("t1", event(name)))
                .expect("valid event");

            assert_eq!(answer_of(waiting).await, json!({}), "{name}");
            assert!(hub.dialog_counts().is_empty(), "{name}");
        }
    }

    #[tokio::test]
    async fn compaction_keeps_dialogs_busy_state_and_queue() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("UserPromptSubmit")))
            .expect("valid event");
        let delivery = hub.send_prompt("t1", "later".into(), None).await;
        assert_eq!(delivery.expect("accepted"), ApiClaudePromptDelivery::Queued);
        let (_, _waiting) =
            open_dialog(&hub, "t1", permission("Bash", json!({"command": "ls"}))).await;

        let mut compact = event("SessionStart");
        compact["source"] = json!("compact");
        hub.hook_event(hook("t1", compact)).expect("valid event");

        assert_eq!(hub.dialog_counts(), HashMap::from([("t1".to_string(), 1)]));
        assert_eq!(
            hub.session("t1", false).await.expect("session").busy,
            Some(true)
        );
        assert_eq!(queued_prompts(&hub, "t1"), (1, 0));
    }

    #[tokio::test]
    async fn state_version_follows_open_decide_and_cancel() {
        let (hub, version, _pty) = hub_with_daemon(claude_in_pane());
        let start = *version.borrow();

        let (dialog_id, waiting) =
            open_dialog(&hub, "t1", permission("Bash", json!({"command": "ls"}))).await;
        let opened = *version.borrow();
        assert!(opened > start);

        hub.decide(
            "t1",
            &dialog_id,
            &ApiClaudeDecision::Allow { always: false },
        )
        .expect("dialog open");
        answer_of(waiting).await;
        let decided = *version.borrow();
        assert!(decided > opened);

        let (_, waiting) =
            open_dialog(&hub, "t1", permission("Bash", json!({"command": "ls"}))).await;
        let reopened = *version.borrow();
        hub.hook_event(hook("t1", event("Stop")))
            .expect("valid event");
        answer_of(waiting).await;
        assert!(*version.borrow() > reopened);

        let unchanged = *version.borrow();
        hub.hook_event(hook("t1", event("Stop")))
            .expect("valid event");
        assert_eq!(*version.borrow(), unchanged);
    }

    #[tokio::test]
    async fn sessions_follow_hooks_and_the_channel() {
        let (hub, version, _pty) = hub_with_daemon(claude_in_pane());
        assert!(hub.session_terminals().is_empty());

        let start = *version.borrow();
        hub.hook_event(hook("t1", event("SessionStart")))
            .expect("valid event");
        assert_eq!(hub.session_terminals(), vec!["t1".to_string()]);
        let attached = *version.borrow();
        assert!(attached > start);

        let polling = tokio::spawn({
            let hub = Arc::clone(&hub);
            async move { hub.poll_channel_for("t2", Duration::from_secs(60)).await }
        });
        for _ in 0..200 {
            if hub.session_terminals().len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(
            hub.session_terminals(),
            vec!["t1".to_string(), "t2".to_string()]
        );
        assert!(*version.borrow() > attached);

        let before_end = *version.borrow();
        hub.hook_event(hook("t2", event("SessionEnd")))
            .expect("valid event");
        assert_eq!(hub.session_terminals(), vec!["t1".to_string()]);
        assert!(*version.borrow() > before_end);
        assert!(polling.await.expect("poll finished").is_empty());
    }

    #[tokio::test]
    async fn a_pane_without_claude_is_never_typed_into() {
        let (hub, _version, mut pty) = hub_with_daemon(ClaudeTerminalInfo::default());
        let delivery = hub.send_prompt("t1", "rm -rf ~".into(), None).await;
        assert!(matches!(delivery, Err(ClaudeRemoteError::NoClaudeSession)));
        assert!(pty.try_recv().is_err());
    }

    #[tokio::test]
    async fn an_unconfirmed_typed_prompt_stops_counting_as_busy() {
        let (hub, _version, mut pty) = hub_with_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("SessionStart")))
            .expect("valid event");
        let first = hub.send_prompt("t1", "/clear".into(), None).await;
        assert_eq!(first.expect("delivered"), ApiClaudePromptDelivery::Pty);
        assert_eq!(
            hub.session("t1", false).await.expect("session").busy,
            Some(true)
        );

        let expired = Instant::now()
            .checked_sub(TYPED_PROMPT_GRACE + Duration::from_secs(1))
            .expect("clock is past the grace period");
        if let Some(typed) = hub
            .terminals
            .lock()
            .get_mut("t1")
            .and_then(|terminal| terminal.typed_prompt.as_mut())
        {
            typed.at = expired;
        }

        assert_eq!(
            hub.session("t1", false).await.expect("session").busy,
            Some(false)
        );
        let second = hub.send_prompt("t1", "hello".into(), None).await;
        assert_eq!(second.expect("delivered"), ApiClaudePromptDelivery::Pty);
        let typed: Vec<String> = std::iter::from_fn(|| pty.try_recv().ok()).collect();
        assert!(typed.contains(&"paste t1 hello".to_string()), "{typed:?}");
    }

    #[tokio::test]
    async fn a_failed_typing_clears_only_its_own_marker() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        hub.hook_event(hook("broken", event("SessionStart")))
            .expect("valid event");

        let delivery = hub.send_prompt("broken", "hello".into(), None).await;

        assert!(matches!(delivery, Err(ClaudeRemoteError::Daemon(_))));
        assert_eq!(
            hub.session("broken", false).await.expect("session").busy,
            Some(false)
        );

        hub.terminals
            .lock()
            .get_mut("broken")
            .expect("terminal state")
            .typed_prompt = Some(TypedPrompt {
            generation: 7,
            at: Instant::now(),
        });
        hub.clear_typed_prompt("broken", 6);
        assert_eq!(
            hub.session("broken", false).await.expect("session").busy,
            Some(true)
        );
    }

    #[tokio::test]
    async fn a_dropped_prompt_request_still_presses_enter() {
        let (hub, _version, mut pty) = hub_with_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("SessionStart")))
            .expect("valid event");
        let request = tokio::spawn({
            let hub = Arc::clone(&hub);
            async move { hub.send_prompt("t1", "hello".into(), None).await }
        });
        assert_eq!(pty.recv().await.as_deref(), Some("paste t1 hello"));

        request.abort();

        let enter = tokio::time::timeout(Duration::from_secs(1), pty.recv()).await;
        assert_eq!(enter.expect("enter pressed").as_deref(), Some("enter t1"));
    }

    #[tokio::test]
    async fn a_new_session_drops_prompts_of_the_old_one() {
        for name in ["SessionStart", "SessionEnd"] {
            let (hub, _version, _pty) = hub_with_daemon(claude_running());
            confirm_channel(&hub, "t1");
            let queued = hub.send_prompt("t1", "pty".into(), None).await;
            assert_eq!(queued.expect("accepted"), ApiClaudePromptDelivery::Queued);
            assert!(
                hub.poll_channel_for("t1", Duration::from_millis(1))
                    .await
                    .is_empty()
            );
            let channel = hub.send_prompt("t1", "channel".into(), None).await;
            assert_eq!(channel.expect("accepted"), ApiClaudePromptDelivery::Channel);
            assert_eq!(queued_prompts(&hub, "t1"), (1, 1), "{name}");

            hub.hook_event(hook("t1", event(name)))
                .expect("valid event");

            assert_eq!(queued_prompts(&hub, "t1"), (0, 0), "{name}");
        }
    }

    #[tokio::test]
    async fn queues_and_prompt_size_are_capped() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("UserPromptSubmit")))
            .expect("valid event");
        for n in 0..MAX_QUEUED_PROMPTS {
            let delivery = hub.send_prompt("t1", format!("prompt {n}"), None).await;
            assert_eq!(delivery.expect("accepted"), ApiClaudePromptDelivery::Queued);
        }
        let overflow = hub.send_prompt("t1", "one too many".into(), None).await;
        assert!(matches!(overflow, Err(ClaudeRemoteError::QueueFull)));

        confirm_channel(&hub, "t2");
        assert!(
            hub.poll_channel_for("t2", Duration::from_millis(1))
                .await
                .is_empty()
        );
        for n in 0..MAX_QUEUED_PROMPTS {
            let delivery = hub.send_prompt("t2", format!("prompt {n}"), None).await;
            assert_eq!(
                delivery.expect("accepted"),
                ApiClaudePromptDelivery::Channel
            );
        }
        let overflow = hub.send_prompt("t2", "one too many".into(), None).await;
        assert!(matches!(overflow, Err(ClaudeRemoteError::QueueFull)));

        let too_long = hub
            .send_prompt("t1", "x".repeat(MAX_PROMPT_BYTES + 1), None)
            .await;
        assert!(matches!(too_long, Err(ClaudeRemoteError::PromptTooLong)));
    }

    #[tokio::test]
    async fn unknown_terminal_is_not_found() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        assert!(matches!(
            hub.session("gone", false).await,
            Err(ClaudeRemoteError::TerminalNotFound(_))
        ));
        assert!(matches!(
            hub.send_prompt("gone", "hi".into(), None).await,
            Err(ClaudeRemoteError::TerminalNotFound(_))
        ));
    }

    #[tokio::test]
    async fn transcript_must_be_a_jsonl_file() {
        let directory = tempfile::tempdir().expect("temp dir");
        let not_jsonl = directory.path().join("s1.txt");
        std::fs::write(&not_jsonl, "").expect("write");
        let not_a_file = directory.path().join("dir.jsonl");
        std::fs::create_dir(&not_a_file).expect("create dir");

        for path in [not_jsonl, not_a_file] {
            let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
            let mut start = event("SessionStart");
            start["transcript_path"] = json!(path.to_string_lossy());
            hub.hook_event(hook("t1", start)).expect("valid event");

            assert!(matches!(
                hub.transcript("t1", None, None, None, None).await,
                Err(ClaudeRemoteError::NoTranscript)
            ));
            assert!(
                !hub.session("t1", false)
                    .await
                    .expect("session")
                    .has_transcript
            );
        }
    }

    #[tokio::test]
    async fn hooks_of_a_crashed_claude_do_not_type_into_the_shell() {
        let (hub, _version, mut pty) = hub_with_daemon(shell_in_pane());
        hub.hook_event(hook("t1", event("SessionStart")))
            .expect("valid event");
        let idle = hub.send_prompt("t1", "rm -rf ~".into(), None).await;
        assert!(matches!(idle, Err(ClaudeRemoteError::NoClaudeSession)));

        hub.hook_event(hook("t1", event("UserPromptSubmit")))
            .expect("valid event");
        let busy = hub.send_prompt("t1", "rm -rf ~".into(), None).await;
        assert!(matches!(busy, Err(ClaudeRemoteError::NoClaudeSession)));

        assert!(pty.try_recv().is_err());
        assert_eq!(queued_prompts(&hub, "t1"), (0, 0));
    }

    #[tokio::test]
    async fn queued_prompts_are_dropped_when_claude_left_the_pane() {
        let (hub, _version, mut pty, daemon) = hub_with_changing_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("UserPromptSubmit")))
            .expect("valid event");
        for text in ["first", "second"] {
            let delivery = hub.send_prompt("t1", text.into(), None).await;
            assert_eq!(delivery.expect("accepted"), ApiClaudePromptDelivery::Queued);
        }
        *daemon.info.lock() = shell_in_pane();

        hub.hook_event(hook("t1", event("Stop")))
            .expect("valid event");

        for _ in 0..200 {
            if queued_prompts(&hub, "t1") == (0, 0) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(queued_prompts(&hub, "t1"), (0, 0));
        assert_eq!(
            hub.session("t1", false).await.expect("session").busy,
            Some(false)
        );
        tokio::time::sleep(ENTER_DELAY * 2).await;
        assert!(pty.try_recv().is_err());
    }

    #[tokio::test]
    async fn events_after_session_end_do_not_resurrect_the_session() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("SessionStart")))
            .expect("valid event");
        hub.hook_event(hook("t1", event("SessionEnd")))
            .expect("valid event");

        for name in ["PostToolUse", "Stop", "SessionStart"] {
            hub.hook_event(hook("t1", event(name)))
                .expect("valid event");
            let session = hub.session("t1", false).await.expect("session");
            assert!(!session.hooks_attached, "{name}");
            assert!(hub.session_terminals().is_empty(), "{name}");
        }

        let mut resume = event("SessionStart");
        resume["source"] = json!("resume");
        hub.hook_event(hook("t1", resume)).expect("valid event");
        assert!(
            hub.session("t1", false)
                .await
                .expect("session")
                .hooks_attached
        );
    }

    #[tokio::test]
    async fn a_late_event_of_an_older_session_changes_nothing() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("SessionStart")))
            .expect("valid event");
        let mut start = event("SessionStart");
        start["session_id"] = json!("s2");
        let current_transcript = transcript_path("s2");
        start["transcript_path"] = json!(current_transcript);
        hub.hook_event(hook("t1", start)).expect("valid event");
        let mut ask = permission("Bash", json!({"command": "ls"}));
        ask["session_id"] = json!("s2");
        let (_, _waiting) = open_dialog(&hub, "t1", ask).await;

        hub.hook_event(hook(
            "t1",
            tool_event("PostToolUse", "Bash", json!({"command": "ls"})),
        ))
        .expect("valid event");
        hub.hook_event(hook("t1", event("SessionEnd")))
            .expect("valid event");

        assert_eq!(hub.dialog_counts(), HashMap::from([("t1".to_string(), 1)]));
        let session = hub.session("t1", false).await.expect("session");
        assert_eq!(session.session_id.as_deref(), Some("s2"));
        assert!(session.hooks_attached);
        let transcript_path = hub
            .terminals
            .lock()
            .get("t1")
            .and_then(|terminal| terminal.transcript_path.clone());
        assert_eq!(
            transcript_path.as_deref(),
            Some(current_transcript.as_str())
        );
    }

    #[tokio::test]
    async fn without_a_session_the_first_event_adopts_its_own() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        hub.hook_event(hook("t1", event("PreToolUse")))
            .expect("valid event");
        let session = hub.session("t1", false).await.expect("session");
        assert_eq!(session.session_id.as_deref(), Some("s1"));
        assert!(session.hooks_attached);
        assert_eq!(session.busy, Some(true));
    }

    #[tokio::test]
    async fn forgetting_closed_terminals_cancels_their_dialogs() {
        let (hub, version, _pty) = hub_with_daemon(claude_in_pane());
        let (_, waiting) =
            open_dialog(&hub, "closed", permission("Bash", json!({"command": "ls"}))).await;
        hub.hook_event(hook("open", event("SessionStart")))
            .expect("valid event");
        let before = *version.borrow();

        hub.retain_terminals(&HashSet::from(["open".to_string()]));

        assert_eq!(answer_of(waiting).await, json!({}));
        assert!(hub.dialog_counts().is_empty());
        assert_eq!(hub.session_terminals(), vec!["open".to_string()]);
        assert!(!hub.terminals.lock().contains_key("closed"));
        assert!(*version.borrow() > before);
    }

    #[tokio::test]
    async fn dialog_ids_differ_between_hub_instances() {
        let (first, _version, _pty) = hub_with_daemon(claude_in_pane());
        let (second, _version, _pty) = hub_with_daemon(claude_in_pane());
        let (first_id, _first) =
            open_dialog(&first, "t1", permission("Bash", json!({"command": "ls"}))).await;
        let (second_id, _second) =
            open_dialog(&second, "t1", permission("Bash", json!({"command": "ls"}))).await;
        assert_ne!(first_id, second_id);
    }

    #[tokio::test]
    async fn clients_see_long_dialog_strings_cut_but_the_hook_gets_them_whole() {
        let (hub, _version, _pty) = hub_with_daemon(claude_in_pane());
        // An odd byte offset, so the cut lands inside a two-byte character.
        let content = format!("x{}", "é".repeat(MAX_DIALOG_STRING_BYTES));
        let input = json!({"file_path": "/a", "edits": [{"new_string": content}]});
        let (dialog_id, waiting) = open_dialog(&hub, "t1", permission("Edit", input.clone())).await;

        let session = hub.session("t1", false).await.expect("session");
        let shown = &session.dialogs[0].tool_input;
        assert_eq!(shown["file_path"], json!("/a"));
        let cut = shown["edits"][0]["new_string"]
            .as_str()
            .expect("string stays a string");
        let kept = cut.strip_suffix(TRUNCATION_MARK).expect("marked cut");
        assert!(kept.len() <= MAX_DIALOG_STRING_BYTES);
        assert!(kept.len() > MAX_DIALOG_STRING_BYTES - 4);
        assert!(content.starts_with(kept));

        hub.decide(
            "t1",
            &dialog_id,
            &ApiClaudeDecision::Allow { always: false },
        )
        .expect("dialog open");
        let answer = answer_of(waiting).await;
        assert_eq!(
            answer["hookSpecificOutput"]["decision"]["updatedInput"],
            input
        );
    }

    #[tokio::test]
    async fn only_typing_probes_the_foreground() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("s1.jsonl");
        std::fs::write(&path, "").expect("write transcript");
        let (hub, _version, mut pty, daemon) = hub_with_changing_daemon(ClaudeTerminalInfo {
            session: Some(okena_core::agent_session::AgentSession {
                agent: "claude".to_string(),
                session_id: "00000000-0000-4000-8000-000000000001".to_string(),
                transcript_path: Some(path.to_string_lossy().into_owned()),
            }),
            ..claude_running()
        });

        hub.session("t1", false).await.expect("session");
        hub.transcript("t1", None, None, None, None)
            .await
            .expect("page");
        assert_eq!(daemon.probes.load(Ordering::Relaxed), 0);

        let delivery = hub.send_prompt("t1", "hi".into(), None).await;
        assert_eq!(delivery.expect("delivered"), ApiClaudePromptDelivery::Pty);
        assert_eq!(pty.recv().await.as_deref(), Some("paste t1 hi"));
        assert_eq!(daemon.probes.load(Ordering::Relaxed), 1);
    }
}
