//! Work driven by an OpenSpec change: which change a session is on, where its
//! idea came from, how far the change has got, and when it needs a person.
//!
//! The process itself belongs to the repository — say, its own `/idea` and `/build`
//! skills interview, write `openspec/changes/<id>/`, create a Linear project
//! with one ticket per task group plus a Verify ticket, and dispatch an agent
//! per ticket. okena starts that process, hands it its sources, and shows its
//! state. These are the shapes for that, with no I/O: reading a change from
//! disk is `okena-openspec`'s, fetching tickets is the task provider's.
//!
//! See `docs/reference/specs.md#spec-work`.

use crate::tasks::TaskState;
use serde::{Deserialize, Serialize};

// ─── The link ───────────────────────────────────────────────────────────────

/// Where a change stands in its life, as the agent driving it last said.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpecPhase {
    /// Interviewing, drafting the change, creating tickets.
    Shaping,
    /// Tickets dispatched; agents building.
    Building,
    /// Built; waiting for a person to test it (the Verify ticket).
    Testing,
    /// Accepted and archived into `openspec/specs/`.
    Done,
}

impl SpecPhase {
    pub fn label(self) -> &'static str {
        match self {
            SpecPhase::Shaping => "shaping",
            SpecPhase::Building => "building",
            SpecPhase::Testing => "testing",
            SpecPhase::Done => "done",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id.trim().to_ascii_lowercase().as_str() {
            "shaping" | "drafting" | "interviewing" => Some(SpecPhase::Shaping),
            "building" | "dispatched" => Some(SpecPhase::Building),
            "testing" | "verify" | "verifying" => Some(SpecPhase::Testing),
            "done" | "archived" => Some(SpecPhase::Done),
            _ => None,
        }
    }
}

/// The OpenSpec change an agent session works on, and its part in it.
///
/// Agent-reported state (`AgentSessionState::spec`): okena seeds it when it
/// starts a spec, links a ticket agent from its ticket's brief, and the agent
/// fills in the rest through `okena_report_spec` as it learns it — the change
/// id `/build` picked, the Linear project, the group it is building.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecLink {
    /// The OpenSpec root, as an absolute path: the repository checkout holding
    /// `openspec/`. `None` when the session's own directory is the root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    /// The change id: its directory under `openspec/changes/`. `None` until
    /// the shaping agent has picked one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
    /// Working title, from the task form, until the proposal has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The task group (`## N.` in `tasks.md`) this session builds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<u32>,
    /// That group's ticket key (`ENG-123`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket: Option<String>,
    /// The change's Linear project: its URL, or its name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linear_project: Option<String>,
    /// The Verify ticket's key: the person's test plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_ticket: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<SpecPhase>,
    /// How okena came to link it, shown under the change: "branch
    /// spec/add-login", "ticket ENG-5053", "detected by an agent", "you".
    /// `None` for a link okena made when it started the session, or one the
    /// agent reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Whether the change wants a wireframe before UI is built: `/build`'s
    /// "Wireframe?" decision, reported with `okena_report_spec`. `None` when
    /// nobody said. See `docs/reference/wireframes.md`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wireframe: Option<bool>,
}

impl SpecLink {
    /// A link to `change`, and nothing else known.
    pub fn to_change(change: impl Into<String>) -> Self {
        Self {
            change: Some(change.into()),
            ..Default::default()
        }
    }

    /// Take every field `update` says; keep the rest. A report names what it
    /// learnt, so a later call that only moves the phase does not forget the
    /// change id. An empty string clears a field.
    pub fn merge(&mut self, update: SpecLink) {
        fn take<T>(into: &mut Option<T>, from: Option<T>, empty: impl Fn(&T) -> bool) {
            if let Some(v) = from {
                *into = (!empty(&v)).then_some(v);
            }
        }
        let blank = |s: &String| s.trim().is_empty();
        take(&mut self.root, update.root, blank);
        take(&mut self.change, update.change, blank);
        take(&mut self.title, update.title, blank);
        take(&mut self.group, update.group, |g| *g == 0);
        take(&mut self.ticket, update.ticket, blank);
        take(&mut self.linear_project, update.linear_project, blank);
        take(&mut self.verify_ticket, update.verify_ticket, blank);
        take(&mut self.phase, update.phase, |_| false);
        take(&mut self.source, update.source, blank);
        take(&mut self.wireframe, update.wireframe, |_| false);
    }

    /// What to call it on one line: the change id, else the working title,
    /// else the ticket a session was linked to without a change.
    pub fn name(&self) -> Option<&str> {
        self.change
            .as_deref()
            .or(self.title.as_deref())
            .or(self.ticket.as_deref())
    }
}

/// The change an agent brief names, as `/build` writes a ticket's brief:
/// ``Part of OpenSpec change `<id>`. `` — or, failing that, the change folder
/// it says to read (`openspec/changes/<id>/`).
///
/// This is how a ticket agent the intake started is linked without anyone
/// telling okena: the brief is the ticket's description.
pub fn change_from_brief(text: &str) -> Option<String> {
    const MARKER: &str = "OpenSpec change `";
    if let Some(at) = text.find(MARKER) {
        let rest = &text[at + MARKER.len()..];
        if let Some(end) = rest.find('`') {
            let id = rest[..end].trim();
            if crate::specs::is_kebab_id(id) {
                return Some(id.to_string());
            }
        }
    }
    const PATH: &str = "openspec/changes/";
    let mut from = 0;
    while let Some(at) = text[from..].find(PATH) {
        let start = from + at + PATH.len();
        let id: String = text[start..]
            .chars()
            .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-')
            .collect();
        // `<id>` itself, as a placeholder in a template, is no change; nor is
        // the archive folder.
        if crate::specs::is_kebab_id(&id) && id != "archive" {
            return Some(id);
        }
        from = start;
    }
    None
}

// ─── Sources ────────────────────────────────────────────────────────────────

/// Where an idea came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// Granola meeting notes.
    Granola,
    Slack,
    Notion,
    Linear,
    GitHub,
    /// Any other link.
    Link,
    /// Text pasted into the form: notes, a transcript, a message.
    Note,
}

impl SourceKind {
    /// Which kind a URL is, by its host.
    pub fn of_url(url: &str) -> Self {
        let host = url
            .split_once("://")
            .map_or(url, |(_, rest)| rest)
            .split(['/', '?', '#'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let is = |domain: &str| host == domain || host.ends_with(&format!(".{domain}"));
        if host.contains("granola") {
            SourceKind::Granola
        } else if is("slack.com") {
            SourceKind::Slack
        } else if is("notion.so") || is("notion.site") || is("notion.com") {
            SourceKind::Notion
        } else if is("linear.app") {
            SourceKind::Linear
        } else if is("github.com") {
            SourceKind::GitHub
        } else {
            SourceKind::Link
        }
    }

    /// What it is, for a person and for the brief.
    pub fn label(self) -> &'static str {
        match self {
            SourceKind::Granola => "Meeting notes (Granola)",
            SourceKind::Slack => "Slack",
            SourceKind::Notion => "Notion page",
            SourceKind::Linear => "Linear ticket",
            SourceKind::GitHub => "GitHub",
            SourceKind::Link => "Link",
            SourceKind::Note => "Pasted notes",
        }
    }

    /// How the agent reads it: with its own connectors, never through okena.
    fn reader(self) -> &'static str {
        match self {
            SourceKind::Granola => {
                "read it with your Granola or Meetings MCP tools; if neither is connected, say so and ask for the notes"
            }
            SourceKind::Slack => {
                "read the thread with your Slack MCP tools (`slack_read_thread`, or `slack_read_channel` for a channel)"
            }
            SourceKind::Notion => "read it with your Notion MCP tools (`notion-fetch`)",
            SourceKind::Linear => "read the issue and its comments with your Linear MCP tools",
            SourceKind::GitHub => "read it with `gh`",
            SourceKind::Link => "fetch it with whatever tool can read it",
            SourceKind::Note => "",
        }
    }
}

/// One source attached to a spec.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecSource {
    pub kind: SourceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Pasted text, for a [`SourceKind::Note`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

impl SpecSource {
    pub fn link(url: impl Into<String>) -> Self {
        let url = url.into();
        Self {
            kind: SourceKind::of_url(&url),
            url: Some(url),
            text: None,
        }
    }

    pub fn note(text: impl Into<String>) -> Self {
        Self {
            kind: SourceKind::Note,
            url: None,
            text: Some(text.into()),
        }
    }
}

/// A single URL on a line of its own, `<…>` and trailing punctuation off.
fn as_url(line: &str) -> Option<&str> {
    let s = line
        .trim()
        .trim_start_matches(['-', '*', '•'])
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim_end_matches([',', ';', '.']);
    let lower = s.to_ascii_lowercase();
    ((lower.starts_with("https://") || lower.starts_with("http://"))
        && !s.contains(char::is_whitespace)
        && s.len() > "https://".len())
    .then_some(s)
}

/// Split what was typed into the Sources box into sources: each line that is
/// a URL on its own is a link; every run of other lines is one pasted note,
/// blank lines inside it kept. Duplicate URLs are dropped.
pub fn parse_sources(text: &str) -> Vec<SpecSource> {
    let mut out: Vec<SpecSource> = Vec::new();
    let mut note: Vec<&str> = Vec::new();
    let flush = |note: &mut Vec<&str>, out: &mut Vec<SpecSource>| {
        let joined = note.join("\n");
        let joined = joined.trim();
        if !joined.is_empty() {
            out.push(SpecSource::note(joined));
        }
        note.clear();
    };
    for line in text.lines() {
        match as_url(line) {
            Some(url) => {
                flush(&mut note, &mut out);
                if !out.iter().any(|s| s.url.as_deref() == Some(url)) {
                    out.push(SpecSource::link(url));
                }
            }
            None => note.push(line),
        }
    }
    flush(&mut note, &mut out);
    out
}

/// Longest pasted note given to the agent whole. A meeting transcript can be
/// long; past this the brief says it was cut, so the agent asks for the rest
/// rather than deciding on half of it.
pub const NOTE_LIMIT: usize = 16_000;

/// The sources as one block of the brief: each link with what it is and how
/// to read it, each pasted note quoted. Empty when there are none.
pub fn compile_sources(sources: &[SpecSource]) -> String {
    let mut lines: Vec<String> = Vec::new();
    for source in sources {
        match (&source.url, &source.text) {
            (Some(url), _) => lines.push(format!(
                "- {}: {url} — {}.",
                source.kind.label(),
                source.kind.reader()
            )),
            (None, Some(text)) => {
                let text = text.trim();
                let (body, cut) = match text.char_indices().nth(NOTE_LIMIT) {
                    Some((at, _)) => (&text[..at], true),
                    None => (text, false),
                };
                lines.push(format!("- {}:", source.kind.label()));
                for l in body.lines() {
                    lines.push(if l.trim().is_empty() {
                        "  >".to_string()
                    } else {
                        format!("  > {l}")
                    });
                }
                if cut {
                    lines.push(format!(
                        "  (cut at {NOTE_LIMIT} characters; ask for the rest if it matters)"
                    ));
                }
            }
            (None, None) => {}
        }
    }
    lines.join("\n")
}

// ─── A change's progress ────────────────────────────────────────────────────

/// One `## N.` group of a change's `tasks.md`: one Linear ticket, one agent,
/// one PR, in the `/build` flow.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecGroup {
    pub number: u32,
    pub title: String,
    /// `Linear: NAN-…`, once `/build` has filed the ticket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub touches: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proves: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// `Cancelled: <reason>`, for a group an update dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancelled: Option<String>,
    /// Ticked tasks.
    pub done: usize,
    pub total: usize,
}

impl SpecGroup {
    pub fn complete(&self) -> bool {
        self.total > 0 && self.done == self.total
    }
}

/// Everything known about a session's change, answered by
/// `ActionRequest::SpecChangeStatus`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecChangeStatus {
    /// The session's link, with the root filled in when it was found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<SpecLink>,
    /// The session the link was read from, when it is not this one: the
    /// parent that started it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_from: Option<String>,
    /// Where the change was read from: a directory, or `origin/spec/<id>`
    /// when it exists only on the spec branch. `None` when it was not found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    /// The proposal's first heading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<SpecGroup>,
}

impl SpecChangeStatus {
    pub fn found(&self) -> bool {
        self.source.is_some()
    }

    /// Ticked and total tasks across groups not cancelled.
    pub fn progress(&self) -> (usize, usize) {
        self.groups
            .iter()
            .filter(|g| g.cancelled.is_none())
            .fold((0, 0), |(d, t), g| (d + g.done, t + g.total))
    }

    /// The phase: archived is done whatever was reported; else what the agent
    /// said; else what the files show (tickets filed → building).
    pub fn phase(&self) -> SpecPhase {
        if self.archived {
            return SpecPhase::Done;
        }
        if let Some(phase) = self.link.as_ref().and_then(|l| l.phase) {
            return phase;
        }
        if self.groups.iter().any(|g| g.ticket.is_some()) {
            SpecPhase::Building
        } else {
            SpecPhase::Shaping
        }
    }

    /// Every ticket the change names: each group's, then the Verify ticket.
    pub fn ticket_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.groups.iter().filter_map(|g| g.ticket.clone()).collect();
        // The session's own ticket and the Verify ticket, for their chips.
        let link = self.link.as_ref();
        for k in [link.and_then(|l| l.ticket.clone()), link.and_then(|l| l.verify_ticket.clone())]
            .into_iter()
            .flatten()
        {
            if !keys.contains(&k) {
                keys.push(k);
            }
        }
        keys
    }
}

// ─── Attention ──────────────────────────────────────────────────────────────

/// What okena knows about one of the change's tickets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TicketFacts {
    pub key: String,
    pub state: TaskState,
    pub labels: Vec<String>,
}

/// The dispatch label prefixes that flag a ticket: okena's intake and the
/// cmd-twr one a repository's `/build` may still write.
const LABEL_PREFIXES: &[&str] = &["okena:", "cmd-twr:"];

fn has_flag(labels: &[String], flag: &str) -> bool {
    labels.iter().any(|l| {
        let l = l.trim().to_ascii_lowercase();
        LABEL_PREFIXES
            .iter()
            .any(|p| l.strip_prefix(p) == Some(flag))
    })
}

/// Why a change needs a person, most urgent first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpecAttention {
    /// A ticket asks a question (`needs-you`), or an agent on the change waits
    /// on a decision.
    NeedsInput {
        tickets: Vec<String>,
        sessions: usize,
    },
    /// A ticket's agent failed.
    Failed { tickets: Vec<String> },
    /// The work is built; the Verify ticket waits for a person to test.
    ReadyToTest { verify: Option<String> },
    /// Tested; `/build <id>` archives it.
    ReadyToArchive,
}

impl SpecAttention {
    /// One line for the banner.
    pub fn headline(&self) -> String {
        fn keys(k: &[String]) -> String {
            k.join(", ")
        }
        match self {
            SpecAttention::NeedsInput { tickets, sessions } => match (tickets.is_empty(), sessions) {
                (false, 0) => format!("Needs your input on {}", keys(tickets)),
                (true, n) => format!(
                    "Needs your input: {n} agent{} waiting",
                    if *n == 1 { "" } else { "s" }
                ),
                (false, n) => format!(
                    "Needs your input on {} and {n} waiting agent{}",
                    keys(tickets),
                    if *n == 1 { "" } else { "s" }
                ),
            },
            SpecAttention::Failed { tickets } => format!("Agent failed on {}", keys(tickets)),
            SpecAttention::ReadyToTest { verify: Some(v) } => {
                format!("Ready to test: the steps are on {v}")
            }
            SpecAttention::ReadyToTest { verify: None } => "Ready to test".to_string(),
            SpecAttention::ReadyToArchive => {
                "Tested: run /build to archive the change".to_string()
            }
        }
    }

    /// Whether it blocks work, rather than waiting on a step only a person
    /// takes at the end.
    pub fn is_blocking(&self) -> bool {
        matches!(
            self,
            SpecAttention::NeedsInput { .. } | SpecAttention::Failed { .. }
        )
    }
}

/// Whether the change needs a person, and why.
///
/// `tickets` are what the provider said about the change's tickets (any
/// order, any subset); `waiting_sessions` how many agent sessions on the
/// change wait on a decision or are blocked. Computed, never stored: every
/// input moves on its own.
pub fn attention(
    status: &SpecChangeStatus,
    tickets: &[TicketFacts],
    waiting_sessions: usize,
) -> Option<SpecAttention> {
    if status.archived {
        return None;
    }
    let flagged = |flag: &str| -> Vec<String> {
        tickets
            .iter()
            .filter(|t| !t.state.is_closed() && has_flag(&t.labels, flag))
            .map(|t| t.key.clone())
            .collect()
    };
    let needs = flagged("needs-you");
    if !needs.is_empty() || waiting_sessions > 0 {
        return Some(SpecAttention::NeedsInput {
            tickets: needs,
            sessions: waiting_sessions,
        });
    }
    let failed = flagged("failed");
    if !failed.is_empty() {
        return Some(SpecAttention::Failed { tickets: failed });
    }

    let verify = status.link.as_ref().and_then(|l| l.verify_ticket.clone());
    let verify_state = verify
        .as_ref()
        .and_then(|v| tickets.iter().find(|t| &t.key == v))
        .map(|t| t.state);
    if verify_state == Some(TaskState::Done) {
        return Some(SpecAttention::ReadyToArchive);
    }
    if verify_state == Some(TaskState::Canceled) {
        return None;
    }

    let groups: Vec<&SpecGroup> = status
        .groups
        .iter()
        .filter(|g| g.cancelled.is_none())
        .collect();
    // Built: every live group's ticket closed, or — with no ticket states to
    // go on — every one of its tasks ticked.
    let built = !groups.is_empty()
        && groups.iter().all(|g| {
            match g
                .ticket
                .as_ref()
                .and_then(|k| tickets.iter().find(|t| &t.key == k))
            {
                Some(t) => t.state.is_closed(),
                None => g.complete(),
            }
        });
    let reported_testing = status.link.as_ref().and_then(|l| l.phase) == Some(SpecPhase::Testing);
    (built || reported_testing).then_some(SpecAttention::ReadyToTest { verify })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ticket_brief_names_its_change() {
        let brief = "Part of OpenSpec change `add-board-export`. Project: https://linear.app/x\n\
                     Read: openspec/changes/add-board-export/proposal.md";
        assert_eq!(change_from_brief(brief).as_deref(), Some("add-board-export"));
    }

    #[test]
    fn a_brief_that_only_names_the_folder_still_links() {
        let brief = "Read openspec/changes/fix-vat-rounding/tasks.md section 2.";
        assert_eq!(change_from_brief(brief).as_deref(), Some("fix-vat-rounding"));
    }

    #[test]
    fn a_template_placeholder_or_the_archive_is_no_change() {
        assert_eq!(change_from_brief("Part of OpenSpec change `<id>`."), None);
        assert_eq!(change_from_brief("see openspec/changes/archive/"), None);
        assert_eq!(change_from_brief("a plain ticket"), None);
    }

    #[test]
    fn a_report_keeps_what_it_does_not_mention() {
        let mut link = SpecLink {
            change: Some("add-x".into()),
            title: Some("Add X".into()),
            ..Default::default()
        };
        link.merge(SpecLink {
            phase: Some(SpecPhase::Building),
            linear_project: Some("https://linear.app/p/1".into()),
            ..Default::default()
        });
        assert_eq!(link.change.as_deref(), Some("add-x"));
        assert_eq!(link.phase, Some(SpecPhase::Building));
        // An empty string clears.
        link.merge(SpecLink {
            title: Some(String::new()),
            ..Default::default()
        });
        assert_eq!(link.title, None);
        assert_eq!(link.name(), Some("add-x"));
    }

    #[test]
    fn phases_read_the_words_agents_use() {
        assert_eq!(SpecPhase::from_id("Archived"), Some(SpecPhase::Done));
        assert_eq!(SpecPhase::from_id("verify"), Some(SpecPhase::Testing));
        assert_eq!(SpecPhase::from_id("nope"), None);
    }

    #[test]
    fn urls_are_told_apart_by_host() {
        assert_eq!(
            SourceKind::of_url("https://acme.slack.com/archives/C1/p2"),
            SourceKind::Slack
        );
        assert_eq!(
            SourceKind::of_url("https://notes.granola.ai/d/abc"),
            SourceKind::Granola
        );
        assert_eq!(
            SourceKind::of_url("https://www.notion.so/team/Page-123"),
            SourceKind::Notion
        );
        assert_eq!(
            SourceKind::of_url("https://linear.app/acme/issue/ENG-12"),
            SourceKind::Linear
        );
        assert_eq!(
            SourceKind::of_url("https://github.com/a/b/pull/1"),
            SourceKind::GitHub
        );
        // A look-alike host is not Slack.
        assert_eq!(
            SourceKind::of_url("https://notslack.com/x"),
            SourceKind::Link
        );
    }

    #[test]
    fn the_sources_box_splits_into_links_and_notes() {
        let typed = "Meeting today:\nwe want exports\n\nmonthly\n\
                     https://acme.slack.com/archives/C1/p2\n\
                     - <https://www.notion.so/Page-1>\n\
                     https://acme.slack.com/archives/C1/p2\n\
                     follow-up note";
        let sources = parse_sources(typed);
        assert_eq!(
            sources,
            vec![
                SpecSource::note("Meeting today:\nwe want exports\n\nmonthly"),
                SpecSource::link("https://acme.slack.com/archives/C1/p2"),
                SpecSource::link("https://www.notion.so/Page-1"),
                SpecSource::note("follow-up note"),
            ]
        );
        assert!(parse_sources("  \n\n").is_empty());
    }

    #[test]
    fn compiled_sources_say_how_to_read_each_link_and_quote_notes() {
        let block = compile_sources(&[
            SpecSource::link("https://acme.slack.com/archives/C1/p2"),
            SpecSource::note("line one\n\nline two"),
        ]);
        assert_eq!(
            block,
            "- Slack: https://acme.slack.com/archives/C1/p2 — read the thread with your Slack MCP tools (`slack_read_thread`, or `slack_read_channel` for a channel).\n\
             - Pasted notes:\n  > line one\n  >\n  > line two"
        );
        assert_eq!(compile_sources(&[]), "");
    }

    #[test]
    fn a_long_note_is_cut_and_says_so() {
        let long = "x".repeat(NOTE_LIMIT + 10);
        let block = compile_sources(&[SpecSource::note(long)]);
        assert!(block.contains("cut at"));
        assert!(block.len() < NOTE_LIMIT + 200);
    }

    fn group(n: u32, ticket: Option<&str>, done: usize, total: usize) -> SpecGroup {
        SpecGroup {
            number: n,
            title: format!("Group {n}"),
            ticket: ticket.map(str::to_string),
            done,
            total,
            ..Default::default()
        }
    }

    fn status(groups: Vec<SpecGroup>, verify: Option<&str>) -> SpecChangeStatus {
        SpecChangeStatus {
            link: Some(SpecLink {
                change: Some("add-x".into()),
                verify_ticket: verify.map(str::to_string),
                ..Default::default()
            }),
            source: Some("/r/openspec/changes/add-x".into()),
            groups,
            ..Default::default()
        }
    }

    fn ticket(key: &str, state: TaskState, labels: &[&str]) -> TicketFacts {
        TicketFacts {
            key: key.into(),
            state,
            labels: labels.iter().map(|l| l.to_string()).collect(),
        }
    }

    #[test]
    fn a_ticket_asking_comes_first() {
        let s = status(
            vec![group(1, Some("ENG-1"), 0, 3), group(2, Some("ENG-2"), 3, 3)],
            Some("ENG-3"),
        );
        let tickets = [
            ticket("ENG-1", TaskState::InProgress, &["cmd-twr:needs-you"]),
            ticket("ENG-2", TaskState::Done, &["okena:failed"]),
        ];
        assert_eq!(
            attention(&s, &tickets, 0),
            Some(SpecAttention::NeedsInput {
                tickets: vec!["ENG-1".into()],
                sessions: 0
            })
        );
    }

    #[test]
    fn a_waiting_agent_on_the_change_needs_input() {
        let s = status(vec![group(1, None, 0, 2)], None);
        let a = attention(&s, &[], 2).expect("attention");
        assert!(a.is_blocking());
        assert_eq!(a.headline(), "Needs your input: 2 agents waiting");
    }

    #[test]
    fn a_failed_ticket_is_flagged_once_nothing_asks() {
        let s = status(vec![group(1, Some("ENG-1"), 1, 3)], None);
        let tickets = [ticket("ENG-1", TaskState::Todo, &["okena:failed"])];
        assert_eq!(
            attention(&s, &tickets, 0),
            Some(SpecAttention::Failed {
                tickets: vec!["ENG-1".into()]
            })
        );
    }

    #[test]
    fn every_ticket_closed_means_ready_to_test() {
        let s = status(
            vec![group(1, Some("ENG-1"), 0, 3), group(2, Some("ENG-2"), 0, 2)],
            Some("ENG-9"),
        );
        let tickets = [
            ticket("ENG-1", TaskState::Done, &["okena:done"]),
            ticket("ENG-2", TaskState::Done, &[]),
            ticket("ENG-9", TaskState::Todo, &[]),
        ];
        assert_eq!(
            attention(&s, &tickets, 0),
            Some(SpecAttention::ReadyToTest {
                verify: Some("ENG-9".into())
            })
        );
    }

    #[test]
    fn work_in_flight_needs_nobody() {
        let s = status(
            vec![group(1, Some("ENG-1"), 3, 3), group(2, Some("ENG-2"), 1, 2)],
            Some("ENG-9"),
        );
        let tickets = [
            ticket("ENG-1", TaskState::Done, &[]),
            ticket("ENG-2", TaskState::InProgress, &["okena:running"]),
        ];
        assert_eq!(attention(&s, &tickets, 0), None);
    }

    #[test]
    fn without_ticket_states_ticked_tasks_count_as_built() {
        let s = status(vec![group(1, None, 2, 2), group(2, None, 1, 1)], None);
        assert_eq!(
            attention(&s, &[], 0),
            Some(SpecAttention::ReadyToTest { verify: None })
        );
    }

    #[test]
    fn a_cancelled_group_does_not_hold_the_change_back() {
        let mut dropped = group(2, Some("ENG-2"), 0, 2);
        dropped.cancelled = Some("not wanted".into());
        let s = status(vec![group(1, Some("ENG-1"), 0, 1), dropped], None);
        let tickets = [ticket("ENG-1", TaskState::Done, &[])];
        assert!(matches!(
            attention(&s, &tickets, 0),
            Some(SpecAttention::ReadyToTest { .. })
        ));
        assert_eq!(s.progress(), (0, 1));
    }

    #[test]
    fn a_done_verify_asks_to_archive_and_an_archived_change_asks_nothing() {
        let mut s = status(vec![group(1, Some("ENG-1"), 1, 1)], Some("ENG-9"));
        let tickets = [
            ticket("ENG-1", TaskState::Done, &[]),
            ticket("ENG-9", TaskState::Done, &[]),
        ];
        assert_eq!(
            attention(&s, &tickets, 0),
            Some(SpecAttention::ReadyToArchive)
        );
        s.archived = true;
        assert_eq!(attention(&s, &tickets, 0), None);
        assert_eq!(s.phase(), SpecPhase::Done);
    }

    #[test]
    fn the_agent_saying_testing_is_enough() {
        let mut s = status(vec![group(1, Some("ENG-1"), 0, 1)], None);
        s.link.as_mut().unwrap().phase = Some(SpecPhase::Testing);
        assert!(matches!(
            attention(&s, &[], 0),
            Some(SpecAttention::ReadyToTest { .. })
        ));
    }

    #[test]
    fn ticket_keys_list_groups_then_verify() {
        let s = status(
            vec![group(1, Some("ENG-1"), 0, 1), group(2, None, 0, 1)],
            Some("ENG-9"),
        );
        assert_eq!(s.ticket_keys(), vec!["ENG-1", "ENG-9"]);
        assert_eq!(s.phase(), SpecPhase::Building);
    }
}
