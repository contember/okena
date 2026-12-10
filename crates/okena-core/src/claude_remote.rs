//! Wire types for "Claude remote": following and steering a `claude` session
//! running in a pane from another client (phone, web).
//!
//! Three parties speak these types:
//! - the `okena claude-remote` CLI, run by `claude` itself as a hook or as an
//!   MCP channel server inside the pane ([`ClaudeHookRequest`],
//!   [`ClaudeChannelPollResponse`]);
//! - the daemon's remote server, which owns pending dialogs and prompt queues;
//! - remote clients, which read the transcript and answer dialogs.

use crate::agent_session::AgentSession;
use crate::agent_status::AgentLifecycle;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A Claude Code hook invocation forwarded by `okena claude-remote hook`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClaudeHookRequest {
    /// `OKENA_TERMINAL_ID` of the pane the hook process runs in.
    pub terminal_id: String,
    /// The hook's stdin JSON, unchanged (`hook_event_name`, `session_id`,
    /// `tool_name`, `tool_input`, `permission_suggestions`, ...).
    pub input: serde_json::Value,
}

/// Prompts handed to the MCP channel server by one long-poll round. Empty when
/// the poll timed out without a prompt.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ClaudeChannelPollResponse {
    pub prompts: Vec<String>,
}

/// Daemon → remote server: what the daemon knows about the agent in one pane
/// (from the lifecycle plugin's agent-status OSC and the pane's process tree).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ClaudeTerminalInfo {
    pub session: Option<AgentSession>,
    pub lifecycle: Option<AgentLifecycle>,
    /// Name of the process the pane's shell runs in the foreground (`comm` on
    /// Linux). `None` when the shell is at its prompt or the probe failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground_command: Option<String>,
    /// The probe saw the pane's shell itself running no process: whatever ran
    /// there has exited. `false` when unsure (failed or unsupported probe).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shell_idle: bool,
    /// The start-up dialog on the pane's screen, when the screen was read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_dialog: Option<ApiClaudeStartupDialog>,
    /// That dialog's question and options as read from the screen, see
    /// [`ApiClaudeStartupDialog::describe`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_text: Option<String>,
}

/// A screen Claude Code shows at start that waits for a choice before the
/// session connects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiClaudeStartupDialog {
    /// "Do you trust this folder": only the user may vouch for a folder.
    Trust,
    /// The development-channels warning `--dangerously-load-development-channels`
    /// causes, which Okena's preload adds for its own channel server.
    Channels,
    /// The first-run onboarding of a fresh Claude config (the theme picker,
    /// then the login method).
    Onboarding,
    /// The Bypass Permissions confirmation `--dangerously-skip-permissions`
    /// shows until it was accepted once.
    BypassPermissions,
    /// The session picker of `--resume` without a session id.
    ResumePicker,
    /// Any other list of options. A screen a newer daemon names and this
    /// build does not know reads as this too.
    #[serde(other)]
    Unknown,
}

/// Longest `startup_text`; a screen is a few hundred characters.
const STARTUP_TEXT_MAX_CHARS: usize = 1000;

/// Whether `line` is the option `label`, whole or only its start: Claude Code
/// wraps a label too wide for the pane onto the next line, or cuts it with `…`.
/// A start under ten characters is too short to tell the label apart.
fn shows_option(line: &str, label: &str) -> bool {
    let start = line.strip_suffix('…').map_or(line, str::trim_end);
    line == label || (start.len() >= 10 && label.starts_with(start))
}

/// A screen line without its indent and the `❯` selection marker.
fn option_text(line: &str) -> &str {
    line.trim().trim_start_matches('❯').trim_start()
}

/// The column where a list line's text starts, past its indent, the `❯`
/// selection marker and the `✔` that marks a current choice, and that text.
fn list_text(line: &str) -> (usize, &str) {
    let mut rest = line.trim_start();
    for marker in ['❯', '✔'] {
        if let Some(after) = rest.strip_prefix(marker) {
            rest = after.trim_start();
        }
    }
    let column = line[..line.len() - rest.len()].chars().count();
    (column, rest.trim_end())
}

/// The last selection list on a screen.
struct OptionList {
    /// Index of the list's first line.
    first: usize,
    /// Index of the line after its last.
    end: usize,
    options: Vec<String>,
}

/// The last selection list in `lines`: the line Claude marks with `❯` and
/// the options next to it whose text starts in the same column (an unselected
/// option is indented by the marker's width). A deeper line continues the
/// option above it, which a narrow pane wrapped.
fn option_list(lines: &[&str]) -> Option<OptionList> {
    let selected = lines
        .iter()
        .rposition(|line| line.trim_start().starts_with('❯'))?;
    let (column, text) = list_text(lines[selected]);
    // An empty `❯` line is Claude's own prompt, not a choice.
    if text.is_empty() {
        return None;
    }
    // A list marks one line; another `❯` line is a shell prompt.
    let belongs = |line: &str| {
        let (line_column, text) = list_text(line);
        !line.trim_start().starts_with('❯') && !text.is_empty() && line_column >= column
    };
    let mut first = selected;
    while first > 0 && belongs(lines[first - 1]) {
        first -= 1;
    }
    // A deeper line with no option above it is not part of the list.
    while list_text(lines[first]).0 > column {
        first += 1;
    }
    let mut end = selected + 1;
    while end < lines.len() && belongs(lines[end]) {
        end += 1;
    }
    let mut options: Vec<String> = Vec::new();
    for line in &lines[first..end] {
        let (line_column, text) = list_text(line);
        match options.last_mut() {
            Some(option) if line_column > column => {
                option.push(' ');
                option.push_str(text);
            }
            _ => options.push(text.to_string()),
        }
    }
    Some(OptionList {
        first,
        end,
        options,
    })
}

/// The index of the last rule in `lines`.
fn last_rule(lines: &[&str]) -> Option<usize> {
    lines.iter().rposition(|line| is_rule(line))
}

/// The text between a list and what bounds it above: the last rule, a `❯`
/// line (text above a shell prompt is left from before it) or the screen's
/// top, see [`joined`]. The flag says whether a rule bounds it.
fn heading(above: &[&str]) -> (String, bool) {
    let bound = above
        .iter()
        .rposition(|line| is_rule(line) || line.trim_start().starts_with('❯'));
    let by_rule = bound.is_some_and(|line| is_rule(above[line]));
    let start = bound.map_or(0, |line| line + 1);
    (joined(&above[start..]), by_rule)
}

/// `lines` trimmed and joined by spaces, so text a narrow pane wrapped still
/// reads whole.
fn joined(lines: &[&str]) -> String {
    lines
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// A line drawn across a dialog: box-drawing or dash characters only.
fn is_rule(line: &str) -> bool {
    let line = line.trim();
    !line.is_empty()
        && line
            .chars()
            .all(|ch| matches!(ch, '─' | '━' | '╌' | '═' | '-'))
}

impl ApiClaudeStartupDialog {
    /// The dialog Claude shows on `screen` (a pane's visible text), if any.
    /// Callers read the screen only while `claude` runs in the foreground and
    /// has not connected. Other than the answerable dialogs, a screen is named
    /// by its last list of options only, since text above it may be left from
    /// an earlier program.
    pub fn detect(screen: &str) -> Option<Self> {
        let answerable = [Self::Trust, Self::Channels].into_iter().find(|dialog| {
            (dialog
                .marker()
                .is_some_and(|marker| screen.contains(marker))
                && screen.lines().any(|line| dialog.is_confirm_option(line)))
                || dialog.options_on_screen(screen)
        });
        if answerable.is_some() {
            return answerable;
        }
        let lines: Vec<&str> = screen.lines().collect();
        let list = option_list(&lines)?;
        let has_option = |label: &str| list.options.iter().any(|option| option == label);
        if has_option("No, exit") && has_option("Yes, I accept") {
            return Some(Self::BypassPermissions);
        }
        let (heading, under_rule) = heading(&lines[..list.first]);
        if heading.starts_with("Resume session")
            && joined(&lines[list.end..]).contains("Enter to resume")
        {
            return Some(Self::ResumePicker);
        }
        if heading.contains("Choose the text style that looks best with your terminal")
            || heading.ends_with("Select login method:")
        {
            return Some(Self::Onboarding);
        }
        // Claude draws a dialog under a rule, with its question above the
        // options; its own input box has none, a shell no rule.
        let dialog_shaped = under_rule && !heading.is_empty();
        (dialog_shaped && list.options.len() >= 2).then_some(Self::Unknown)
    }

    /// What a person would read on the dialog's screen: its question (the
    /// line under the rule that opens the dialog, else the paragraph above the
    /// options) and the options' labels, as `"<question> [<a> | <b>]"`. `None`
    /// when the screen shows no list of options.
    pub fn describe(screen: &str) -> Option<String> {
        let lines: Vec<&str> = screen.lines().collect();
        let list = option_list(&lines)?;
        let above = &lines[..list.first];
        // Text above a shell prompt is left from before it.
        let above = above
            .iter()
            .rposition(|line| line.trim_start().starts_with('❯'))
            .map_or(above, |prompt| &above[prompt + 1..]);
        let question = match last_rule(above) {
            Some(rule) => above[rule + 1..]
                .iter()
                .map(|line| line.trim())
                .find(|line| !line.is_empty())
                .map(str::to_string),
            None => {
                let end = above
                    .iter()
                    .rposition(|line| !line.trim().is_empty())
                    .map(|last| last + 1);
                end.map(|end| {
                    let start = above[..end]
                        .iter()
                        .rposition(|line| line.trim().is_empty() || is_rule(line))
                        .map_or(0, |gap| gap + 1);
                    above[start..end]
                        .iter()
                        .map(|line| line.trim())
                        .collect::<Vec<_>>()
                        .join(" ")
                })
            }
        };
        let options = list.options.join(" | ");
        let text = match question {
            Some(question) if !question.is_empty() => format!("{question} [{options}]"),
            _ => format!("[{options}]"),
        };
        Some(text.chars().take(STARTUP_TEXT_MAX_CHARS).collect())
    }

    /// Whether `claude start` answers this dialog itself: the channel warning
    /// always, the folder trust with `--trust`. The others wait for a person.
    pub fn is_answerable(self) -> bool {
        matches!(self, Self::Trust | Self::Channels)
    }

    /// Whether each of the dialog's options stands on a line of its own (any
    /// one spelling per option). A short pane scrolls the title off while the
    /// options stay visible.
    fn options_on_screen(self, screen: &str) -> bool {
        let options: &[&[&str]] = match self {
            // Claude Code labels the cancel option by whether the folder's
            // settings ask for permissions.
            Self::Trust => &[
                &["Yes, I trust this folder"],
                &["No, exit", "No, continue without these permissions"],
            ],
            Self::Channels => &[&["1. I am using this for local development"], &["2. Exit"]],
            _ => return false,
        };
        let lines: Vec<&str> = screen.lines().map(option_text).collect();
        options.iter().all(|spellings| {
            spellings
                .iter()
                .any(|option| lines.iter().any(|line| shows_option(line, option)))
        })
    }

    /// The option that accepts the dialog, as Claude prints it; `None` for
    /// the dialogs `claude start` leaves to a person.
    fn confirm_label(self) -> Option<&'static str> {
        match self {
            Self::Trust => Some("Yes, I trust this folder"),
            Self::Channels => Some("1. I am using this for local development"),
            _ => None,
        }
    }

    /// Whether the screen `line` is the confirming option, selected or not,
    /// whole or cut short by a narrow pane.
    pub fn is_confirm_option(self, line: &str) -> bool {
        self.confirm_label()
            .is_some_and(|label| shows_option(option_text(line), label))
    }

    /// Whether the confirming option is the selected one (`❯` before it).
    pub fn confirm_selected(self, screen: &str) -> bool {
        screen
            .lines()
            .any(|line| line.trim_start().starts_with('❯') && self.is_confirm_option(line))
    }

    /// The title line of an answerable dialog.
    fn marker(self) -> Option<&'static str> {
        match self {
            Self::Trust => Some("Accessing workspace:"),
            Self::Channels => Some("WARNING: Loading development channels"),
            _ => None,
        }
    }
}

/// What a remote client sees of the Claude session in one pane.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApiClaudeSession {
    pub terminal_id: String,
    /// Session id reported by the agent (lifecycle plugin or our hooks).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Whether a transcript can be read for this pane.
    pub has_transcript: bool,
    /// Whether our hooks have reported from this pane, i.e. dialogs can be
    /// answered remotely.
    pub hooks_attached: bool,
    /// Whether the MCP channel server is connected, i.e. prompts are delivered
    /// through the channel instead of the PTY.
    pub channel_attached: bool,
    /// Whether Claude is in the middle of a turn. `None` when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub busy: Option<bool>,
    /// Prompts accepted from remote clients but not yet delivered.
    pub queued_prompts: u32,
    /// Open dialogs, oldest first.
    pub dialogs: Vec<ApiClaudeDialog>,
    /// Subagents between their `SubagentStart` and `SubagentStop` hooks,
    /// oldest first. Empty when hooks are not attached.
    #[serde(default)]
    pub running_subagents: Vec<ApiClaudeRunningSubagent>,
    /// Pull requests the session created or touched, newest first.
    #[serde(default)]
    pub pr_links: Vec<ApiClaudePrLink>,
    /// The start-up dialog `claude` waits on before it connects; `null` once
    /// it connected or when none is shown.
    #[serde(default)]
    pub startup_dialog: Option<ApiClaudeStartupDialog>,
    /// The start-up dialog's question and option labels as read from the
    /// screen (`"<question> [<a> | <b>]"`), present with `startup_dialog`.
    /// Read-only: nothing answers it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_text: Option<String>,
    /// The pane's foreground process (`claude`, `vim`, ...), probed only on
    /// request (`?probe_foreground=true`) while `claude` is not connected.
    /// Absent at a shell prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground_command: Option<String>,
}

/// A pull request Claude Code recorded in the session transcript (a `pr-link`
/// record), deduplicated by `url`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiClaudePrLink {
    pub number: u64,
    /// Always `https://`.
    pub url: String,
    /// `owner/repo`.
    pub repository: String,
    /// The newest record's timestamp, RFC 3339 as Claude Code wrote it.
    pub last_seen_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiClaudeRunningSubagent {
    pub agent_id: String,
    /// `general-purpose`, `Explore`, a custom agent's name, ...
    pub agent_type: String,
}

/// The subagents of the pane's current session, from Claude's metadata files.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApiClaudeSubagentList {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Oldest first.
    pub subagents: Vec<ApiClaudeSubagent>,
}

/// A subagent started in the session. Its transcript is read with the
/// transcript route's `agent_id`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApiClaudeSubagent {
    pub agent_id: String,
    /// The `Agent` tool call that started it, when Claude recorded it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Listed in [`ApiClaudeSession::running_subagents`].
    pub running: bool,
}

/// A permission dialog Claude is showing in the terminal, mirrored from a
/// `PermissionRequest` hook. The client picks the UI from `tool_name`:
/// `AskUserQuestion` → questions, `ExitPlanMode` → plan approval, anything else
/// → allow / deny.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApiClaudeDialog {
    pub id: String,
    pub tool_name: String,
    pub tool_input: serde_json::Value,
    /// `permission_suggestions` from the hook input, as Claude sent them.
    #[serde(default)]
    pub permission_suggestions: Vec<serde_json::Value>,
    pub created_at_ms: u64,
}

/// A remote client's answer to an [`ApiClaudeDialog`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case", deny_unknown_fields)]
pub enum ApiClaudeDecision {
    /// Allow once, or also for the rest of the session (`always`), which applies
    /// the dialog's `permission_suggestions` with `destination: "session"`.
    Allow {
        #[serde(default)]
        always: bool,
    },
    Deny {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// Answers for `AskUserQuestion`: question text → chosen label (or free
    /// text). Multi-select answers are comma-separated labels.
    Answer { answers: BTreeMap<String, String> },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApiClaudePromptRequest {
    pub text: String,
    /// Refuse (`409`) unless the pane runs this Claude session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_session_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiClaudePromptDelivery {
    /// Pushed to the MCP channel; Claude picks it up after the current turn.
    Channel,
    /// Typed into the idle terminal.
    Pty,
    /// Held until Claude finishes its turn, then typed into the terminal.
    Queued,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApiClaudePromptResponse {
    pub delivery: ApiClaudePromptDelivery,
}

/// One page of the session transcript.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApiClaudeTranscriptPage {
    /// Session the entries belong to. A client that holds entries of another
    /// session must drop them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub entries: Vec<ApiClaudeEntry>,
    /// Opaque cursor to pass back to get only newer entries.
    pub cursor: u64,
    /// Opaque cursor to pass back as `before` to get the entries before this
    /// page. 0 when the page reaches the start of the transcript (and from a
    /// daemon that predates older pages).
    #[serde(default)]
    pub start: u64,
    /// True when the entries replace everything the client had (first page,
    /// another session, or a rewritten transcript).
    pub reset: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiClaudePromptOrigin {
    /// Typed in the terminal (or by Okena's PTY fallback).
    Terminal,
    /// Delivered through the MCP channel.
    Channel,
}

/// A transcript entry, reduced to what a chat view renders.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ApiClaudeEntry {
    User {
        uuid: String,
        /// When Claude recorded the entry: its transcript line's RFC 3339
        /// `timestamp`.
        #[serde(default)]
        timestamp: Option<String>,
        text: String,
        origin: ApiClaudePromptOrigin,
    },
    Assistant {
        uuid: String,
        /// When Claude recorded the entry: its transcript line's RFC 3339
        /// `timestamp`.
        #[serde(default)]
        timestamp: Option<String>,
        text: String,
    },
    ToolUse {
        uuid: String,
        /// When Claude recorded the entry: its transcript line's RFC 3339
        /// `timestamp`.
        #[serde(default)]
        timestamp: Option<String>,
        tool_use_id: String,
        name: String,
        /// One line describing the call (command, file path, pattern, ...).
        summary: String,
    },
    ToolResult {
        uuid: String,
        /// When Claude recorded the entry: its transcript line's RFC 3339
        /// `timestamp`.
        #[serde(default)]
        timestamp: Option<String>,
        tool_use_id: String,
        /// Result text, truncated.
        text: String,
        is_error: bool,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn session_from_a_server_without_pr_links_has_none() {
        let session: ApiClaudeSession = serde_json::from_value(json!({
            "terminal_id": "t1",
            "has_transcript": true,
            "hooks_attached": true,
            "channel_attached": false,
            "queued_prompts": 0,
            "dialogs": [],
        }))
        .expect("session");
        assert_eq!(session.pr_links, Vec::new());
    }

    const TRUST_SCREEN: &str = "\
 Accessing workspace:

 /var/tmp/project

 Quick safety check: Is this a project you created or one you trust?

 ❯ No, exit
   Yes, I trust this folder

 Enter to confirm · Esc to cancel";

    const CHANNELS_SCREEN: &str = "\
  WARNING: Loading development channels

  Channels: server:okena-remote

  ❯ 1. I am using this for local development
    2. Exit";

    #[test]
    fn startup_dialogs_are_detected_with_their_selection() {
        let trust = ApiClaudeStartupDialog::detect(TRUST_SCREEN);
        assert_eq!(trust, Some(ApiClaudeStartupDialog::Trust));
        assert!(!ApiClaudeStartupDialog::Trust.confirm_selected(TRUST_SCREEN));
        let moved = TRUST_SCREEN
            .replace("❯ No, exit", "  No, exit")
            .replace("  Yes, I trust", "❯ Yes, I trust");
        assert!(ApiClaudeStartupDialog::Trust.confirm_selected(&moved));

        let channels = ApiClaudeStartupDialog::detect(CHANNELS_SCREEN);
        assert_eq!(channels, Some(ApiClaudeStartupDialog::Channels));
        assert!(ApiClaudeStartupDialog::Channels.confirm_selected(CHANNELS_SCREEN));
    }

    #[test]
    fn the_channels_dialog_is_detected_from_its_options_without_the_title() {
        // A short pane: the title and the channel list scrolled off.
        let options_only = "  ❯ 1. I am using this for local development\n    2. Exit";
        assert_eq!(
            ApiClaudeStartupDialog::detect(options_only),
            Some(ApiClaudeStartupDialog::Channels)
        );
        assert!(ApiClaudeStartupDialog::Channels.confirm_selected(options_only));
        // Selection moved to Exit: still the dialog, confirm not selected.
        let on_exit = "    1. I am using this for local development\n  ❯ 2. Exit";
        assert_eq!(
            ApiClaudeStartupDialog::detect(on_exit),
            Some(ApiClaudeStartupDialog::Channels)
        );
        assert!(!ApiClaudeStartupDialog::Channels.confirm_selected(on_exit));
    }

    #[test]
    fn the_trust_dialog_is_detected_from_its_options_without_the_title() {
        // A short pane: the title and the folder path scrolled off.
        let options_only =
            " ❯ No, exit\n   Yes, I trust this folder\n\n Enter to confirm · Esc to cancel";
        assert_eq!(
            ApiClaudeStartupDialog::detect(options_only),
            Some(ApiClaudeStartupDialog::Trust)
        );
        assert!(!ApiClaudeStartupDialog::Trust.confirm_selected(options_only));
        // The cancel label when the folder's settings ask for permissions.
        let with_permissions =
            "   No, continue without these permissions\n ❯ Yes, I trust this folder";
        assert_eq!(
            ApiClaudeStartupDialog::detect(with_permissions),
            Some(ApiClaudeStartupDialog::Trust)
        );
        assert!(ApiClaudeStartupDialog::Trust.confirm_selected(with_permissions));
    }

    #[test]
    fn a_label_truncated_by_a_narrow_pane_still_counts() {
        let narrow = " ❯ No, continue without…\n   Yes, I trust this folder";
        assert_eq!(
            ApiClaudeStartupDialog::detect(narrow),
            Some(ApiClaudeStartupDialog::Trust)
        );
        let channels = "  ❯ 1. I am using this for local dev…\n    2. Exit";
        assert_eq!(
            ApiClaudeStartupDialog::detect(channels),
            Some(ApiClaudeStartupDialog::Channels)
        );
        assert!(ApiClaudeStartupDialog::Channels.confirm_selected(channels));
        // A cut too short to tell the label apart is not the trust dialog,
        // and without a dialog's rule and question no screen at all.
        assert_eq!(
            ApiClaudeStartupDialog::detect(" ❯ No…\n   Yes, I trust this folder"),
            None
        );
    }

    #[test]
    fn a_label_wrapped_by_a_narrow_pane_counts_by_its_first_line() {
        let channels = "  ❯ 1. I am using this for\n       local development\n    2. Exit";
        assert_eq!(
            ApiClaudeStartupDialog::detect(channels),
            Some(ApiClaudeStartupDialog::Channels)
        );
        assert!(ApiClaudeStartupDialog::Channels.confirm_selected(channels));
        // The description joins the wrapped label.
        assert_eq!(
            ApiClaudeStartupDialog::describe(channels).as_deref(),
            Some("[1. I am using this for local development | 2. Exit]")
        );
        // A first line too short to tell the label apart is not the trust
        // dialog, and without a dialog's rule and question no screen at all.
        assert_eq!(
            ApiClaudeStartupDialog::detect(" ❯ No, cont\n   inue\n   Yes, I trust this folder"),
            None
        );
    }

    #[test]
    fn the_trust_options_need_both_lines_on_their_own() {
        for screen in [
            " ❯ No, exit",
            "   Yes, I trust this folder",
            "> answer \"Yes, I trust this folder\" or \"No, exit\"",
        ] {
            assert_eq!(ApiClaudeStartupDialog::detect(screen), None, "{screen}");
        }
    }

    #[test]
    fn the_channels_options_need_both_lines_on_their_own() {
        for screen in [
            "  ❯ 1. I am using this for local development",
            "  2. Exit",
            "> pick \"1. I am using this for local development\" or \"2. Exit\"",
        ] {
            assert_eq!(ApiClaudeStartupDialog::detect(screen), None, "{screen}");
        }
    }

    #[test]
    fn a_transcript_quoting_a_dialog_is_not_one() {
        assert_eq!(
            ApiClaudeStartupDialog::detect("> says \"Yes, I trust this folder\" in the docs"),
            None
        );
        assert_eq!(ApiClaudeStartupDialog::detect("$ ls\nsrc"), None);
    }

    // Screens of Claude Code 2.1.340 in a 100-column pane, trailing spaces cut.
    const ONBOARDING_THEME_SCREEN: &str = "\
.......█ █   █ █..........................................

 Let's get started.

 Choose the text style that looks best with your terminal
 To change this later, run /theme

 ❯ ✔ Auto (match terminal)
     Dark mode
     Light mode
     Dark mode (colorblind-friendly)

 ╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌
  1  function greet() {
 ╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌
  Syntax theme: Monokai Extended (ctrl+t to disable)";

    const ONBOARDING_LOGIN_SCREEN: &str = "\
 Claude Code can be used with your Claude subscription or billed based on API usage through your
 Console account.

 Select login method:

 ❯ 1. Claude account with subscription · Individual, Team, or Enterprise
   2. Anthropic Console account · API usage billing
   3. 3rd-party platform · Bedrock, Microsoft Foundry, Google Vertex AI";

    const BYPASS_SCREEN: &str = "\
────────────────────────────────────────────────────────────
  WARNING: Claude Code running in Bypass Permissions mode

  In Bypass Permissions mode, Claude Code will not ask for your approval before running
  potentially dangerous commands.

  https://code.claude.com/docs/en/security

  ❯ No, exit
    Yes, I accept

  Enter to confirm · Esc to cancel";

    const RESUME_SCREEN: &str = "\
────────────────────────────────────────────────────────────
  Resume session

  ⌕ type to search
    proj

  ❯ fix the login bug
    now · 886 bytes

  Space to preview · Enter to resume · ctrl+a to show all projects · ctrl+b to only show current
  branch · ctrl+r to rename · Esc to close";

    /// Claude's own prompt once it runs, with a shell prompt that uses `❯` above.
    const CLAUDE_PROMPT_SCREEN: &str = "\
❯ claude
 ▐▛███▛█   Claude Code v2.1.340
▝▜██████▀  Opus 5.5 · API Usage Billing
  1 more notice hidden (ctrl+o to expand)
────────────────────────────────────────────────────────────
❯ Try \"refactor <filepath>\"
────────────────────────────────────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents";

    #[test]
    fn the_blocking_startup_screens_are_named_with_their_text() {
        use ApiClaudeStartupDialog::{BypassPermissions, Onboarding, ResumePicker};
        let cases = [
            (
                ONBOARDING_THEME_SCREEN,
                Onboarding,
                "Choose the text style that looks best with your terminal To change this later, \
                 run /theme [Auto (match terminal) | Dark mode | Light mode | \
                 Dark mode (colorblind-friendly)]",
            ),
            (
                ONBOARDING_LOGIN_SCREEN,
                Onboarding,
                "Select login method: [1. Claude account with subscription · Individual, Team, \
                 or Enterprise | 2. Anthropic Console account · API usage billing | \
                 3. 3rd-party platform · Bedrock, Microsoft Foundry, Google Vertex AI]",
            ),
            (
                BYPASS_SCREEN,
                BypassPermissions,
                "WARNING: Claude Code running in Bypass Permissions mode [No, exit | Yes, I accept]",
            ),
            (
                RESUME_SCREEN,
                ResumePicker,
                "Resume session [fix the login bug | now · 886 bytes]",
            ),
        ];
        for (screen, dialog, text) in cases {
            assert_eq!(
                ApiClaudeStartupDialog::detect(screen),
                Some(dialog),
                "{screen}"
            );
            assert_eq!(
                ApiClaudeStartupDialog::describe(screen).as_deref(),
                Some(text)
            );
            assert!(!dialog.is_answerable());
            assert!(!dialog.confirm_selected(screen));
        }
    }

    #[test]
    fn the_answerable_dialogs_are_described_too() {
        assert_eq!(
            ApiClaudeStartupDialog::describe(TRUST_SCREEN).as_deref(),
            Some(
                "Quick safety check: Is this a project you created or one you trust? [No, exit | Yes, I trust this folder]"
            )
        );
        assert_eq!(
            ApiClaudeStartupDialog::describe(CHANNELS_SCREEN).as_deref(),
            Some(
                "Channels: server:okena-remote [1. I am using this for local development | 2. Exit]"
            )
        );
    }

    #[test]
    fn another_list_of_options_is_an_unknown_screen() {
        let screen = "\
────────────────────────────────────────
 Use Claude Code's terminal setup?

 ❯ 1. Yes, use recommended settings
   2. No, maybe later with /terminal-setup";
        assert_eq!(
            ApiClaudeStartupDialog::detect(screen),
            Some(ApiClaudeStartupDialog::Unknown)
        );
        assert_eq!(
            ApiClaudeStartupDialog::describe(screen).as_deref(),
            Some(
                "Use Claude Code's terminal setup? [1. Yes, use recommended settings | 2. No, maybe later with /terminal-setup]"
            )
        );
    }

    #[test]
    fn an_unknown_screen_with_a_wrapped_option_is_described_whole() {
        let screen = "\
────────────────────────────────────────
 Use Claude Code's terminal setup?

 ❯ 1. Yes, use recommended
      settings
   2. No, maybe later";
        assert_eq!(
            ApiClaudeStartupDialog::detect(screen),
            Some(ApiClaudeStartupDialog::Unknown)
        );
        assert_eq!(
            ApiClaudeStartupDialog::describe(screen).as_deref(),
            Some(
                "Use Claude Code's terminal setup? [1. Yes, use recommended settings | 2. No, maybe later]"
            )
        );
    }

    #[test]
    fn claudes_own_prompt_is_no_startup_screen() {
        assert_eq!(ApiClaudeStartupDialog::detect(CLAUDE_PROMPT_SCREEN), None);
        assert_eq!(ApiClaudeStartupDialog::detect("❯ claude\n"), None);
        // A multi-line prompt in Claude's input box, and the same without
        // the box's rules.
        let prompt = "❯ Explain the parser\n  and show examples";
        let boxed = format!("────────────\n{prompt}\n────────────\n  ? for shortcuts");
        for screen in [prompt, boxed.as_str()] {
            assert_eq!(ApiClaudeStartupDialog::detect(screen), None, "{screen}");
        }
        // A prompt quoting a screen's title is no screen.
        assert_eq!(
            ApiClaudeStartupDialog::detect(
                "❯ Explain Choose the text style that looks best with your terminal"
            ),
            None
        );
    }

    #[test]
    fn shell_history_is_no_startup_screen() {
        for screen in [
            "❯ cd proj\n❯ export X=1\n❯ ",
            "❯ cd proj\n❯ claude",
            "❯ git branch\n  main\n* fix\n❯ claude",
        ] {
            assert_eq!(ApiClaudeStartupDialog::detect(screen), None, "{screen}");
            assert_ne!(
                ApiClaudeStartupDialog::describe(screen).as_deref(),
                Some("[]"),
                "{screen}"
            );
        }
    }

    #[test]
    fn a_screen_left_by_an_exited_claude_does_not_name_the_new_one() {
        // The bypass warning answered "No, exit", then a new claude without
        // the flag drew its own prompt below.
        let screen = format!(
            "{BYPASS_SCREEN}\n$ claude\n ▐▛███▛█   Claude Code v2.1.340\n\
             ────────────\n❯ \n────────────\n  ? for shortcuts"
        );
        assert_eq!(ApiClaudeStartupDialog::detect(&screen), None);
        assert_eq!(ApiClaudeStartupDialog::describe(&screen), None);
    }

    #[test]
    fn text_above_a_shell_prompt_does_not_name_the_screen() {
        // An exited claude's input box, then `git branch` at a `❯` shell
        // prompt, then a new claude that has not drawn yet.
        let screen = "\
────────────
❯ 
────────────
  ? for shortcuts
❯ git branch
  * fix
  main
❯ claude";
        assert_eq!(ApiClaudeStartupDialog::detect(screen), None);
        // An old theme picker above a new list, no rule between.
        let theme = " Choose the text style that looks best with your terminal\n \
                     ❯ ✔ Auto (match terminal)\n     Dark mode\n\n❯ 1. One\n  2. Two";
        assert_eq!(ApiClaudeStartupDialog::detect(theme), None);
    }

    #[test]
    fn a_new_screen_is_described_without_text_left_above_it() {
        // An exited claude's bypass warning, then a new one's theme picker.
        let screen = format!(
            "{BYPASS_SCREEN}\n\n Choose the text style that looks best with your terminal\n\n ❯ ✔ Auto (match terminal)\n     Dark mode"
        );
        assert_eq!(
            ApiClaudeStartupDialog::detect(&screen),
            Some(ApiClaudeStartupDialog::Onboarding)
        );
        assert_eq!(
            ApiClaudeStartupDialog::describe(&screen).as_deref(),
            Some(
                "Choose the text style that looks best with your terminal [Auto (match terminal) | Dark mode]"
            )
        );
    }

    #[test]
    fn a_resume_footer_wrapped_by_a_narrow_pane_still_names_the_picker() {
        let screen = "\
────────────────────
  Resume session

  ❯ fix the login bug
    now · 886 bytes

  Space to preview · Enter to
  resume · Esc to close";
        assert_eq!(
            ApiClaudeStartupDialog::detect(screen),
            Some(ApiClaudeStartupDialog::ResumePicker)
        );
    }

    #[test]
    fn a_title_wrapped_by_a_narrow_pane_still_names_the_screen() {
        let bypass = "\
──────────────────────────────
  WARNING: Claude Code running
  in Bypass Permissions mode

  ❯ No, exit
    Yes, I accept";
        assert_eq!(
            ApiClaudeStartupDialog::detect(bypass),
            Some(ApiClaudeStartupDialog::BypassPermissions)
        );
        let theme = "\
 Choose the text style that looks
 best with your terminal

 ❯ ✔ Auto (match terminal)
     Dark mode";
        assert_eq!(
            ApiClaudeStartupDialog::detect(theme),
            Some(ApiClaudeStartupDialog::Onboarding)
        );
    }

    #[test]
    fn a_screen_name_this_build_does_not_know_reads_as_unknown() {
        let dialog: ApiClaudeStartupDialog =
            serde_json::from_value(json!("a_future_screen")).expect("decodes");
        assert_eq!(dialog, ApiClaudeStartupDialog::Unknown);
        assert_eq!(
            serde_json::to_value(ApiClaudeStartupDialog::BypassPermissions).expect("encodes"),
            json!("bypass_permissions")
        );
    }

    #[test]
    fn startup_text_is_capped() {
        let long = format!("{}\n❯ a\n  b", "x".repeat(5000));
        let text = ApiClaudeStartupDialog::describe(&long).expect("described");
        assert_eq!(text.chars().count(), STARTUP_TEXT_MAX_CHARS);
    }

    #[test]
    fn session_serializes_a_missing_startup_dialog_as_null() {
        let session: ApiClaudeSession = serde_json::from_value(json!({
            "terminal_id": "t1",
            "has_transcript": false,
            "hooks_attached": false,
            "channel_attached": false,
            "queued_prompts": 0,
            "dialogs": [],
        }))
        .expect("session");
        let value = serde_json::to_value(&session).expect("encodes");
        assert_eq!(value["startup_dialog"], serde_json::Value::Null);
    }
}
