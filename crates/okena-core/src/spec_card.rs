//! What a session panel's SPEC card shows and offers, decided without a UI.
//!
//! The card is a title, a phase chip and a row of identifier chips — the
//! change, the ticket, the Linear project, the Verify ticket — each opening
//! what it names. Under it, at most one primary action for the state the link
//! is in; everything else goes in the section's ⋯ menu. Kept here, GPUI-free,
//! so which action is primary and where a chip leads are tested once.

use crate::spec_detect::{DetectState, SpecDetection};
use crate::spec_work::{SpecChangeStatus, SpecLink, SpecPhase};
use crate::tasks::{GroupAxis, Task};

/// Where a click on a chip or the title goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChipTarget {
    /// A web page: a Linear ticket or project.
    Url(String),
    /// A ticket okena knows only by key: opened in the Tasks view, which
    /// fetches it.
    Ticket(String),
    /// A file in the Library: `root_key` is the spec origin's Library key.
    LibraryDoc { root_key: String, path: String },
    /// Nothing to open (a change only on its `spec/<id>` branch).
    Nothing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChipKind {
    Change,
    Ticket,
    Project,
    Verify,
}

/// One identifier on the card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chip {
    pub kind: ChipKind,
    /// Short: `add-login`, `ENG-5087`, the project's name.
    pub label: String,
    /// The full name and state, for hover.
    pub tooltip: String,
    pub target: ChipTarget,
}

/// The Library key of the spec origin at `root`, as discovery keys a root
/// known by its path.
pub fn spec_root_key(root: &str) -> String {
    crate::library::origin_key(
        crate::library::OriginType::Spec,
        &crate::specs::path_root_key(root),
    )
}

fn ticket_chip(kind: ChipKind, key: &str, tickets: &[Task]) -> Chip {
    let task = tickets.iter().find(|t| t.display_key.eq_ignore_ascii_case(key));
    let tooltip = match task {
        Some(t) => format!("{key} · {}\n{}", t.status_name(), t.title),
        None => key.to_string(),
    };
    let target = match task.map(|t| t.url.clone()).filter(|u| !u.is_empty()) {
        Some(url) => ChipTarget::Url(url),
        None => ChipTarget::Ticket(key.to_string()),
    };
    let label = match kind {
        ChipKind::Verify => format!("Verify {key}"),
        _ => key.to_string(),
    };
    Chip {
        kind,
        label,
        tooltip,
        target,
    }
}

/// The project's name and page: a URL as the agent reported it, else the
/// page a known ticket's project group carries.
fn project_chip(project: &str, tickets: &[Task]) -> Chip {
    if project.starts_with("http") {
        let name = tickets
            .iter()
            .filter_map(|t| t.group(&GroupAxis::Project))
            .find(|g| g.url.as_deref() == Some(project))
            .map(|g| g.name.clone())
            .unwrap_or_else(|| "Linear project".into());
        return Chip {
            kind: ChipKind::Project,
            tooltip: format!("Linear project: {name}"),
            label: name,
            target: ChipTarget::Url(project.to_string()),
        };
    }
    let group = tickets
        .iter()
        .filter_map(|t| t.group(&GroupAxis::Project))
        .find(|g| g.name == project);
    let tooltip = match group.and_then(|g| g.status.as_deref()) {
        Some(status) => format!("Linear project: {project} · {status}"),
        None => format!("Linear project: {project}"),
    };
    Chip {
        kind: ChipKind::Project,
        label: project.to_string(),
        tooltip,
        target: group
            .and_then(|g| g.url.clone())
            .map_or(ChipTarget::Nothing, ChipTarget::Url),
    }
}

/// Where the change opens: its proposal in the Library, in the root okena
/// read it from (a `/build` spec worktree, the checkout, the archive);
/// nothing when it is only on its `spec/<id>` branch or was not found.
fn change_chip(change: &str, status: Option<&SpecChangeStatus>, root: &str) -> Chip {
    let source = status.and_then(|s| s.source.clone());
    let on_branch = source.as_deref().is_some_and(|s| s.starts_with("origin/"));
    let archived = status.is_some_and(|s| s.archived);
    let mut tooltip = format!("OpenSpec change {change}");
    if let Some(title) = status.and_then(|s| s.title.as_deref()) {
        tooltip.push_str(&format!("\n{title}"));
    }
    if archived {
        tooltip.push_str("\narchived");
    } else if on_branch {
        tooltip.push_str(&format!("\nonly on {}", source.clone().unwrap_or_default()));
    } else if source.is_none() && status.is_some() {
        tooltip.push_str("\nnot on disk yet");
    }
    const MARK: &str = "/openspec/changes/";
    let target = match source.as_deref().filter(|_| !on_branch) {
        Some(dir) => match dir.find(MARK) {
            Some(at) => ChipTarget::LibraryDoc {
                root_key: spec_root_key(&dir[..at]),
                path: format!("{}/proposal.md", dir[at + 1..].trim_end_matches('/')),
            },
            None => ChipTarget::LibraryDoc {
                root_key: spec_root_key(root),
                path: format!("openspec/changes/{change}/proposal.md"),
            },
        },
        None => ChipTarget::Nothing,
    };
    Chip {
        kind: ChipKind::Change,
        label: change.to_string(),
        tooltip,
        target,
    }
}

/// The card's identifier chips, in reading order: change, ticket, project,
/// Verify ticket. `root` is where the change lives (the link's root, else the
/// session's directory); `tickets` are the ones okena has fetched.
pub fn chips(
    link: &SpecLink,
    status: Option<&SpecChangeStatus>,
    root: &str,
    tickets: &[Task],
) -> Vec<Chip> {
    let reported = status.and_then(|s| s.link.as_ref());
    let pick = |own: &Option<String>, f: fn(&SpecLink) -> &Option<String>| {
        own.clone()
            .or_else(|| reported.and_then(|r| f(r).clone()))
            .filter(|v| !v.trim().is_empty())
    };
    let mut out = Vec::new();
    if let Some(change) = pick(&link.change, |l| &l.change) {
        out.push(change_chip(&change, status, root));
    }
    if let Some(ticket) = pick(&link.ticket, |l| &l.ticket) {
        out.push(ticket_chip(ChipKind::Ticket, &ticket, tickets));
    }
    if let Some(project) = pick(&link.linear_project, |l| &l.linear_project) {
        out.push(project_chip(&project, tickets));
    }
    if let Some(verify) = pick(&link.verify_ticket, |l| &l.verify_ticket) {
        out.push(ticket_chip(ChipKind::Verify, &verify, tickets));
    }
    out
}

/// Where the card's title leads: the change, else the Linear project, else
/// the ticket — the first of those that opens something.
pub fn title_target(chips: &[Chip]) -> ChipTarget {
    [ChipKind::Change, ChipKind::Project, ChipKind::Ticket]
        .iter()
        .filter_map(|kind| chips.iter().find(|c| c.kind == *kind))
        .map(|c| c.target.clone())
        .find(|t| *t != ChipTarget::Nothing)
        .unwrap_or(ChipTarget::Nothing)
}

/// The phase to show: the status's, else the link's. `None` for a link to a
/// ticket or project with no change, which has no phase.
pub fn phase(link: &SpecLink, status: Option<&SpecChangeStatus>) -> Option<SpecPhase> {
    if link.change.is_none() && link.phase.is_none() {
        return None;
    }
    status.map(|s| s.phase()).or(link.phase)
}

// ─── Actions ────────────────────────────────────────────────────────────────

/// Something the card offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpecAction {
    /// Open the picker: "Link…" when unlinked, "Change link…" when linked.
    Link,
    Unlink,
    /// Take the detection's suggestion.
    Accept,
    Dismiss,
    /// Undo a link detection made.
    UndoAutoLink,
    Detect,
    CreateSpec,
    MakeTask,
    OpenInLinear,
    OpenChange,
    /// Start another agent on the change, grouped with this session.
    NewAgent,
}

impl SpecAction {
    /// Stable id, for element ids.
    pub fn id(self) -> &'static str {
        match self {
            SpecAction::Link => "link",
            SpecAction::Unlink => "unlink",
            SpecAction::Accept => "accept",
            SpecAction::Dismiss => "dismiss",
            SpecAction::UndoAutoLink => "undo",
            SpecAction::Detect => "detect",
            SpecAction::CreateSpec => "create-spec",
            SpecAction::MakeTask => "make-task",
            SpecAction::OpenInLinear => "open-linear",
            SpecAction::OpenChange => "open-change",
            SpecAction::NewAgent => "new-agent",
        }
    }

    /// What it says, `linked` telling the picker's two names apart.
    pub fn label(self, linked: bool) -> &'static str {
        match self {
            SpecAction::Link if linked => "Change link…",
            SpecAction::Link => "Link…",
            SpecAction::Unlink => "Unlink",
            SpecAction::Accept => "Link",
            SpecAction::Dismiss => "Dismiss",
            SpecAction::UndoAutoLink => "Undo auto-link",
            SpecAction::Detect if linked => "Detect again",
            SpecAction::Detect => "Detect",
            SpecAction::CreateSpec if linked => "Create spec",
            SpecAction::CreateSpec => "Create spec from this session",
            SpecAction::MakeTask => "Make this a task",
            SpecAction::OpenInLinear => "Open in Linear",
            SpecAction::OpenChange => "Open change",
            SpecAction::NewAgent => "New agent on this spec",
        }
    }
}

/// The card's actions: at most one primary, the rest for the ⋯ menu (or, on
/// an unlinked session, as text links beside the primary).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpecActions {
    pub primary: Option<SpecAction>,
    pub more: Vec<SpecAction>,
}

/// What the card offers for the state it is in.
///
/// - Linked to a change: no primary — the card itself is the thing to click.
/// - Linked to a ticket or project with no change: Create spec.
/// - A suggestion waiting: Link (accept it).
/// - Unlinked: Link… (the picker).
/// - Detecting, or linked through a parent session: nothing to change here.
pub fn actions(
    link: Option<&SpecLink>,
    inherited: bool,
    detect: Option<&SpecDetection>,
    chips: &[Chip],
) -> SpecActions {
    let opens = |kind: ChipKind| {
        chips
            .iter()
            .any(|c| c.kind == kind && c.target != ChipTarget::Nothing)
    };
    let mut more = Vec::new();
    let linear = opens(ChipKind::Project) || opens(ChipKind::Ticket);
    match link {
        Some(link) => {
            let no_change = link.change.is_none() && link.phase.is_none();
            let primary = (!inherited && no_change).then_some(SpecAction::CreateSpec);
            if opens(ChipKind::Change) {
                more.push(SpecAction::OpenChange);
            }
            if linear {
                more.push(SpecAction::OpenInLinear);
            }
            // Another agent on the same change, in this one's group.
            if link.change.is_some() {
                more.push(SpecAction::NewAgent);
            }
            if !inherited {
                more.push(SpecAction::Link);
                if detect.is_some_and(|d| d.state == DetectState::Linked) {
                    more.push(SpecAction::UndoAutoLink);
                }
                if link.ticket.is_none() {
                    more.push(SpecAction::MakeTask);
                }
                more.push(SpecAction::Detect);
                more.push(SpecAction::Unlink);
            }
            SpecActions { primary, more }
        }
        None => {
            let state = detect.map(|d| d.state);
            if state == Some(DetectState::Running) {
                return SpecActions::default();
            }
            let suggestion = detect.is_some_and(|d| d.suggestion.is_some());
            let primary = if suggestion {
                if state == Some(DetectState::Suggested) {
                    more.push(SpecAction::Dismiss);
                }
                more.push(SpecAction::Link);
                SpecAction::Accept
            } else {
                SpecAction::Link
            };
            more.extend([SpecAction::CreateSpec, SpecAction::MakeTask, SpecAction::Detect]);
            SpecActions {
                primary: Some(primary),
                more,
            }
        }
    }
}

/// The compact card's one line: the title cut to `max` characters with an
/// ellipsis, and the whole of it for hover.
pub fn compact_title(title: &str, max: usize) -> (String, String) {
    let title = title.trim();
    let short = if title.chars().count() > max {
        let cut: String = title.chars().take(max.saturating_sub(1)).collect();
        format!("{}…", cut.trim_end())
    } else {
        title.to_string()
    };
    (short, title.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec_work::SpecGroup;
    use crate::tasks::TaskGroup;

    fn task(key: &str, url: &str, project: Option<(&str, &str)>) -> Task {
        serde_json::from_value(serde_json::json!({
            "id": { "provider": "linear", "external_id": key },
            "display_key": key,
            "title": format!("Title of {key}"),
            "state": "in_progress",
            "state_name": "In Progress",
            "url": url,
            "branch_name": "",
            "updated_at": "",
            "kind": "task",
            "groups": project.map(|(name, url)| vec![TaskGroup {
                axis: GroupAxis::Project,
                id: "p1".into(),
                name: name.into(),
                status: Some("Started".into()),
                progress: None,
                url: Some(url.into()),
            }]).unwrap_or_default(),
        }))
        .expect("task")
    }

    fn found(change: &str) -> SpecChangeStatus {
        SpecChangeStatus {
            link: Some(SpecLink::to_change(change)),
            source: Some(format!("/r/webapp/openspec/changes/{change}")),
            groups: vec![SpecGroup {
                number: 1,
                title: "A".into(),
                total: 1,
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn chips_open_the_ticket_the_project_and_the_change() {
        let link = SpecLink {
            change: Some("add-login".into()),
            ticket: Some("ENG-5087".into()),
            linear_project: Some("UI library".into()),
            ..Default::default()
        };
        let tickets = [task("ENG-5087", "https://linear.app/n/issue/ENG-5087", Some(("UI library", "https://linear.app/n/project/ui")))];
        let status = found("add-login");
        let c = chips(&link, Some(&status), "/r/webapp", &tickets);
        assert_eq!(c.iter().map(|c| c.kind).collect::<Vec<_>>(), [ChipKind::Change, ChipKind::Ticket, ChipKind::Project]);
        assert_eq!(
            c[0].target,
            ChipTarget::LibraryDoc {
                root_key: "spec:path:/r/webapp".into(),
                path: "openspec/changes/add-login/proposal.md".into()
            }
        );
        assert_eq!(c[1].target, ChipTarget::Url("https://linear.app/n/issue/ENG-5087".into()));
        assert_eq!(c[1].tooltip, "ENG-5087 · In Progress\nTitle of ENG-5087");
        assert_eq!(c[2].target, ChipTarget::Url("https://linear.app/n/project/ui".into()));
        assert_eq!(c[2].tooltip, "Linear project: UI library · Started");
        assert_eq!(title_target(&c), c[0].target);
    }

    #[test]
    fn an_unknown_ticket_opens_in_tasks_and_an_unfetched_project_opens_nothing() {
        let link = SpecLink {
            ticket: Some("ENG-1".into()),
            linear_project: Some("Billing".into()),
            ..Default::default()
        };
        let c = chips(&link, None, "/r", &[]);
        assert_eq!(c[0].target, ChipTarget::Ticket("ENG-1".into()));
        assert_eq!(c[1].target, ChipTarget::Nothing);
        // The title falls back past the project, which opens nothing, to the ticket.
        assert_eq!(title_target(&c), ChipTarget::Ticket("ENG-1".into()));
        assert_eq!(phase(&link, None), None);
    }

    #[test]
    fn a_change_only_on_its_branch_opens_nothing_and_says_so() {
        let mut status = found("x");
        status.source = Some("origin/spec/x".into());
        let c = chips(&SpecLink::to_change("x"), Some(&status), "/r", &[]);
        assert_eq!(c[0].target, ChipTarget::Nothing);
        assert!(c[0].tooltip.contains("only on origin/spec/x"), "{}", c[0].tooltip);
    }

    #[test]
    fn a_project_url_is_named_by_the_ticket_that_carries_it() {
        let link = SpecLink {
            linear_project: Some("https://linear.app/n/project/ui".into()),
            ..Default::default()
        };
        let tickets = [task("ENG-2", "", Some(("UI library", "https://linear.app/n/project/ui")))];
        let c = chips(&link, None, "/r", &tickets);
        assert_eq!(c[0].label, "UI library");
        let c = chips(&link, None, "/r", &[]);
        assert_eq!(c[0].label, "Linear project");
    }

    #[test]
    fn one_primary_action_per_state() {
        let ticket_only = SpecLink {
            ticket: Some("ENG-1".into()),
            ..Default::default()
        };
        let c = chips(&ticket_only, None, "/r", &[]);
        let a = actions(Some(&ticket_only), false, None, &c);
        assert_eq!(a.primary, Some(SpecAction::CreateSpec));
        assert!(a.more.contains(&SpecAction::Unlink));
        assert!(a.more.contains(&SpecAction::OpenInLinear));
        assert!(!a.more.contains(&SpecAction::MakeTask), "it already has a ticket");

        let change = SpecLink::to_change("x");
        let status = found("x");
        let c = chips(&change, Some(&status), "/r", &[]);
        let a = actions(Some(&change), false, None, &c);
        assert_eq!(a.primary, None);
        assert_eq!(a.more.first(), Some(&SpecAction::OpenChange));
        assert!(!a.more.contains(&SpecAction::UndoAutoLink));

        let auto = SpecDetection {
            state: DetectState::Linked,
            ..Default::default()
        };
        assert!(actions(Some(&change), false, Some(&auto), &c).more.contains(&SpecAction::UndoAutoLink));

        assert!(a.more.contains(&SpecAction::NewAgent), "another agent on the change");

        // Through a parent: open, or join with another agent, but nothing to
        // change here.
        let a = actions(Some(&change), true, None, &c);
        assert_eq!(a.primary, None);
        assert_eq!(a.more, [SpecAction::OpenChange, SpecAction::NewAgent]);
    }

    #[test]
    fn unlinked_offers_link_a_suggestion_offers_accept_detecting_offers_nothing() {
        let a = actions(None, false, None, &[]);
        assert_eq!(a.primary, Some(SpecAction::Link));
        assert_eq!(a.more, [SpecAction::CreateSpec, SpecAction::MakeTask, SpecAction::Detect]);

        let suggested = SpecDetection {
            state: DetectState::Suggested,
            suggestion: Some(SpecLink::to_change("x")),
            ..Default::default()
        };
        let a = actions(None, false, Some(&suggested), &[]);
        assert_eq!(a.primary, Some(SpecAction::Accept));
        assert_eq!(a.more[..2], [SpecAction::Dismiss, SpecAction::Link]);

        let running = SpecDetection::default();
        assert_eq!(actions(None, false, Some(&running), &[]), SpecActions::default());
    }

    #[test]
    fn labels_say_link_or_change_link() {
        assert_eq!(SpecAction::Link.label(false), "Link…");
        assert_eq!(SpecAction::Link.label(true), "Change link…");
        assert_eq!(SpecAction::Detect.label(true), "Detect again");
    }

    #[test]
    fn a_compact_title_is_cut_with_an_ellipsis() {
        let (short, full) = compact_title(
            "Project defaults for invoice settings: an administration inherits its project's policy",
            30,
        );
        assert_eq!(short, "Project defaults for invoice…");
        assert!(full.ends_with("policy"));
        assert_eq!(compact_title("Short", 30).0, "Short");
    }
}
