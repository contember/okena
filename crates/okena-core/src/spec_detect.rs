//! Finding the spec work an agent session belongs to.
//!
//! A session okena started from a spec or a ticket of one is linked when it
//! starts (`crate::spec_work`). Any other session — one the person started by
//! hand, then did real work in — is linked here, in two passes:
//!
//! 1. **Cheap and deterministic** ([`detect`]): the session's branches,
//!    worktree paths, brief, linked tasks, touched files and pull requests,
//!    read in a fixed order. A ticket key found on the way is looked up once
//!    (its "Part of OpenSpec change" line, its Linear project).
//! 2. **A small classifier agent**, only when the first pass finds nothing:
//!    it reads what the session did and answers with a change, a ticket or a
//!    project and how sure it is. [`verdict`] turns that into an automatic
//!    link, a suggestion, or nothing.
//!
//! What either pass did is kept on the session as a [`SpecDetection`], so the
//! panel can say "Detecting…", offer a suggestion, or undo an automatic link,
//! and so neither pass runs twice on its own. The transitions are the
//! functions at the bottom, so the daemon and the tests share them.

use serde::{Deserialize, Serialize};

use crate::harness::AgentSessionState;
use crate::spec_work::{SpecLink, change_from_brief};

// ─── Evidence ───────────────────────────────────────────────────────────────

/// What okena can read of a session without asking anyone.
#[derive(Clone, Debug, Default)]
pub struct Evidence {
    /// Branches of the session's checkouts, and the branches it pushed.
    pub branches: Vec<String>,
    /// The session's directory and its worktrees' paths.
    pub paths: Vec<String>,
    /// The brief the session was started with.
    pub brief: Option<String>,
    /// Keys of the tasks the session is linked to (`ENG-5053`).
    pub tasks: Vec<String>,
    /// Files the session's branches touched, relative to their repository.
    pub files: Vec<String>,
    /// Its pull requests: title and body, one string each.
    pub prs: Vec<String>,
}

/// What a ticket says about the spec work it belongs to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TicketSpec {
    /// From its "Part of OpenSpec change `<id>`" line, or a sibling's.
    pub change: Option<String>,
    /// Its Linear project's name.
    pub project: Option<String>,
    pub title: Option<String>,
}

/// The change a spec branch carries: `spec/<id>`, with or without a remote.
pub fn change_in_branch(branch: &str) -> Option<String> {
    let branch = branch.trim();
    let branch = branch.strip_prefix("origin/").unwrap_or(branch);
    let id = branch.strip_prefix("spec/")?;
    crate::specs::is_kebab_id(id).then(|| id.to_string())
}

/// The change a spec worktree is for: `…/worktrees/spec-<id>`, as `/build`
/// names the worktree it writes the change in.
pub fn change_in_path(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.split(['/', '\\']).filter(|s| !s.is_empty()).collect();
    parts.windows(2).rev().find_map(|w| {
        let id = w[1].strip_prefix("spec-")?;
        (w[0] == "worktrees" && crate::specs::is_kebab_id(id)).then(|| id.to_string())
    })
}

/// `KEY-123` at the start of `s`, uppercased, when what follows is the end or
/// a separator.
fn key_at(s: &str) -> Option<String> {
    let letters = s.chars().take_while(|c| c.is_ascii_alphabetic()).count();
    if !(2..=10).contains(&letters) || !s[letters..].starts_with('-') {
        return None;
    }
    let rest = &s[letters + 1..];
    let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
    if !(1..=6).contains(&digits) {
        return None;
    }
    match rest[digits..].chars().next() {
        None | Some('-') | Some('_') | Some('/') => {
            Some(format!("{}-{}", s[..letters].to_ascii_uppercase(), &rest[..digits]))
        }
        _ => None,
    }
}

/// The ticket a branch is named after: `eng-5053-add-login`,
/// `alice/ENG-5053`, `feature/eng-5053_login` → `ENG-5053`.
pub fn ticket_in_branch(branch: &str) -> Option<String> {
    let name = branch.trim().rsplit('/').next()?;
    key_at(name)
}

/// Ticket keys written in text, in uppercase as a person or Linear writes
/// them (`ENG-5053`, `https://linear.app/x/issue/ENG-5053/…`), first seen
/// first, each once.
pub fn tickets_in_text(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-')) {
        let upper = word.chars().take_while(|c| c.is_ascii_uppercase()).count();
        if upper < 2 || !word.starts_with(|c: char| c.is_ascii_uppercase()) {
            continue;
        }
        if let Some(key) = key_at(word)
            && word[..upper].len() == key.find('-').unwrap_or(0)
            && !out.contains(&key)
        {
            out.push(key);
        }
    }
    out
}

/// The change most of `files` sit under: `openspec/changes/<id>/…`. Archived
/// changes are not a session's work in progress.
pub fn change_in_files(files: &[String]) -> Option<String> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for file in files {
        let Some(at) = file.find("openspec/changes/") else {
            continue;
        };
        let rest = &file[at + "openspec/changes/".len()..];
        let Some((id, _)) = rest.split_once('/') else {
            continue;
        };
        if id == "archive" || !crate::specs::is_kebab_id(id) {
            continue;
        }
        match counts.iter_mut().find(|(c, _)| c == id) {
            Some((_, n)) => *n += 1,
            None => counts.push((id.to_string(), 1)),
        }
    }
    // Most files wins; of equals, the first seen.
    let best = counts.iter().map(|(_, n)| *n).max()?;
    counts.into_iter().find(|(_, n)| *n == best).map(|(id, _)| id)
}

/// The first pass: the session's spec work from what okena can read, in this
/// order, first match wins —
///
/// 1. a branch `spec/<id>`;
/// 2. a worktree `…/worktrees/spec-<id>`;
/// 3. the brief naming a change;
/// 4. a linked task whose ticket belongs to a change;
/// 5. a ticket key in a branch name (`eng-5053-…`) whose ticket belongs to one;
/// 6. files touched under `openspec/changes/<id>/`;
/// 7. a pull request naming a change, then a ticket of one;
/// 8. failing all of those, the first ticket found that has a Linear project,
///    linked to its ticket and project with no change.
///
/// `resolve` looks a ticket up; it is asked about each key at most once. The
/// link it returns says where it came from in `source`.
pub fn detect(
    evidence: &Evidence,
    resolve: &mut dyn FnMut(&str) -> Option<TicketSpec>,
) -> Option<SpecLink> {
    let link = |change: String, source: String| SpecLink {
        change: Some(change),
        source: Some(source),
        ..Default::default()
    };
    for branch in &evidence.branches {
        if let Some(id) = change_in_branch(branch) {
            return Some(link(id, format!("branch {}", branch.trim())));
        }
    }
    for path in &evidence.paths {
        if let Some(id) = change_in_path(path) {
            return Some(link(id.clone(), format!("worktree spec-{id}")));
        }
    }
    if let Some(id) = evidence.brief.as_deref().and_then(change_from_brief) {
        return Some(link(id, "the session's brief".into()));
    }

    let mut asked: Vec<(String, Option<TicketSpec>)> = Vec::new();
    let mut lookup = |key: &str| -> Option<TicketSpec> {
        if let Some((_, found)) = asked.iter().find(|(k, _)| k == key) {
            return found.clone();
        }
        let found = resolve(key);
        asked.push((key.to_string(), found.clone()));
        found
    };
    let ticket_link = |key: &str, spec: &TicketSpec, source: String| SpecLink {
        change: spec.change.clone(),
        ticket: Some(key.to_string()),
        linear_project: spec.project.clone(),
        title: spec.title.clone().filter(|_| spec.change.is_none()),
        source: Some(source),
        ..Default::default()
    };

    for key in &evidence.tasks {
        if let Some(spec) = lookup(key)
            && spec.change.is_some()
        {
            return Some(ticket_link(key, &spec, format!("ticket {key}")));
        }
    }
    for branch in &evidence.branches {
        if let Some(key) = ticket_in_branch(branch)
            && let Some(spec) = lookup(&key)
            && spec.change.is_some()
        {
            return Some(ticket_link(&key, &spec, format!("ticket {key}, from the branch")));
        }
    }
    if let Some(id) = change_in_files(&evidence.files) {
        return Some(link(id.clone(), format!("files under openspec/changes/{id}")));
    }
    for pr in &evidence.prs {
        if let Some(id) = change_from_brief(pr) {
            return Some(link(id, "a pull request".into()));
        }
    }
    let pr_keys: Vec<String> = evidence.prs.iter().flat_map(|t| tickets_in_text(t)).collect();
    for key in &pr_keys {
        if let Some(spec) = lookup(key)
            && spec.change.is_some()
        {
            return Some(ticket_link(key, &spec, format!("ticket {key}, from a pull request")));
        }
    }

    // No change anywhere: a ticket in a Linear project is still the work it
    // belongs to.
    let keys = evidence
        .tasks
        .iter()
        .cloned()
        .chain(evidence.branches.iter().filter_map(|b| ticket_in_branch(b)))
        .chain(pr_keys);
    for key in keys {
        if let Some(spec) = lookup(&key)
            && spec.project.is_some()
        {
            return Some(ticket_link(&key, &spec, format!("ticket {key}")));
        }
    }
    None
}

// ─── The classifier's answer ────────────────────────────────────────────────

/// What the classifier agent answers, as JSON.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct ClassifierAnswer {
    #[serde(default)]
    pub change: Option<String>,
    #[serde(default)]
    pub ticket: Option<String>,
    #[serde(default)]
    pub linear_project: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    /// 0–1; 0–100 is read as a percentage.
    #[serde(default)]
    pub confidence: f32,
    #[serde(default)]
    pub reason: Option<String>,
}

/// At or above this, the answer is linked without asking (and can be undone).
pub const AUTO_LINK: f32 = 0.8;
/// At or above this, it is offered as a suggestion; below, it is dropped.
pub const SUGGEST: f32 = 0.45;

/// The last JSON object in an agent's output: its answer, after whatever it
/// said first. `None` when there is none, or it is not an answer.
pub fn parse_answer(output: &str) -> Option<ClassifierAnswer> {
    let mut end = output.len();
    while let Some(close) = output[..end].rfind('}') {
        // Walk back to the `{` that opens this object.
        let bytes = output.as_bytes();
        let mut depth = 0i32;
        let mut open = None;
        for i in (0..=close).rev() {
            match bytes[i] {
                b'}' => depth += 1,
                b'{' => {
                    depth -= 1;
                    if depth == 0 {
                        open = Some(i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let open = open?;
        if let Ok(answer) = serde_json::from_str::<ClassifierAnswer>(&output[open..=close]) {
            return Some(answer);
        }
        end = open;
    }
    None
}

/// What to do with an answer.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// Sure enough to link without asking.
    Link(SpecLink),
    /// Worth offering: "Looks like change X — Link / Dismiss".
    Suggest(SpecLink),
    Nothing,
}

/// Decide what an answer is worth. The confidence the agent gives is capped
/// by what okena can check: a change id that is not a kebab id names nothing,
/// and one that is not among `known` changes (when okena knows any) is at
/// most a suggestion, because a model can make a plausible id up.
pub fn verdict(answer: &ClassifierAnswer, known: &[String]) -> Verdict {
    let clean = |s: &Option<String>| {
        s.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("null"))
            .map(str::to_string)
    };
    let change = clean(&answer.change).filter(|c| crate::specs::is_kebab_id(c));
    let ticket = clean(&answer.ticket).map(|t| t.to_ascii_uppercase());
    let project = clean(&answer.linear_project);
    if change.is_none() && ticket.is_none() && project.is_none() {
        return Verdict::Nothing;
    }
    let mut confidence = if answer.confidence > 1.0 {
        answer.confidence / 100.0
    } else {
        answer.confidence
    };
    let unknown = change
        .as_ref()
        .is_some_and(|c| !known.is_empty() && !known.contains(c));
    if unknown {
        confidence = confidence.min(AUTO_LINK - 0.01);
    }
    let link = SpecLink {
        change,
        ticket,
        linear_project: project,
        title: clean(&answer.title),
        source: Some("detected by an agent".into()),
        ..Default::default()
    };
    if confidence >= AUTO_LINK {
        Verdict::Link(link)
    } else if confidence >= SUGGEST {
        Verdict::Suggest(link)
    } else {
        Verdict::Nothing
    }
}

// ─── What detection did, on the session ─────────────────────────────────────

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetectState {
    /// A pass is running.
    #[default]
    Running,
    /// Linked automatically; the link can be undone.
    Linked,
    /// The classifier offers [`SpecDetection::suggestion`].
    Suggested,
    /// Both passes ran and found nothing.
    NotFound,
    /// The person turned a suggestion or an automatic link down, or unlinked:
    /// nothing runs again on its own.
    Dismissed,
    /// A pass could not run; [`SpecDetection::error`] says why.
    Failed,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecDetection {
    pub state: DetectState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<SpecLink>,
    /// The classifier's confidence, in percent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<u8>,
    /// Why it thinks so, in its words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Whether the classifier has run for this session. It runs on its own
    /// once; after that only when asked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub classified: bool,
    /// Unix millis of the last change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
}

/// Whether to look for the session's spec work without being asked: it has no
/// link and nothing has looked yet.
pub fn should_detect(state: Option<&AgentSessionState>) -> bool {
    state.is_none_or(|s| s.spec.is_none() && s.spec_detect.is_none())
}

fn record(state: &mut AgentSessionState, now: u64) -> &mut SpecDetection {
    let d = state.spec_detect.get_or_insert_with(Default::default);
    d.at = Some(now);
    d
}

/// A pass started.
pub fn begin(state: &mut AgentSessionState, now: u64) {
    let d = record(state, now);
    d.state = DetectState::Running;
    d.error = None;
}

/// The first pass ended. A link is taken only while the session has none: a
/// link the person or the agent made is never replaced by a guess.
pub fn found(state: &mut AgentSessionState, link: Option<SpecLink>, now: u64) {
    match link {
        Some(link) if state.spec.is_none() => {
            state.spec = Some(link);
            let d = record(state, now);
            d.state = DetectState::Linked;
            d.suggestion = None;
            d.confidence = None;
            d.reason = None;
        }
        Some(_) => {
            state.spec_detect = None;
        }
        None => {
            let d = record(state, now);
            d.state = if d.classified {
                DetectState::NotFound
            } else {
                DetectState::Running
            };
        }
    }
}

/// The classifier answered.
pub fn classified(state: &mut AgentSessionState, answer: Option<&ClassifierAnswer>, known: &[String], now: u64) {
    let verdict = answer.map_or(Verdict::Nothing, |a| verdict(a, known));
    let has_link = state.spec.is_some();
    let d = record(state, now);
    d.classified = true;
    d.confidence = answer.map(|a| {
        let c = if a.confidence > 1.0 { a.confidence } else { a.confidence * 100.0 };
        c.clamp(0.0, 100.0).round() as u8
    });
    d.reason = answer.and_then(|a| a.reason.clone()).filter(|r| !r.trim().is_empty());
    match verdict {
        Verdict::Link(link) if !has_link => {
            d.state = DetectState::Linked;
            d.suggestion = None;
            state.spec = Some(link);
        }
        Verdict::Link(link) | Verdict::Suggest(link) => {
            d.state = DetectState::Suggested;
            d.suggestion = Some(link);
        }
        Verdict::Nothing => {
            d.state = DetectState::NotFound;
            d.suggestion = None;
        }
    }
}

/// A pass failed.
pub fn failed(state: &mut AgentSessionState, error: String, now: u64) {
    let d = record(state, now);
    d.state = DetectState::Failed;
    d.error = Some(error);
}

/// The person took the suggestion.
pub fn accept(state: &mut AgentSessionState) -> Result<(), String> {
    let link = state
        .spec_detect
        .as_mut()
        .and_then(|d| d.suggestion.take())
        .ok_or("there is no suggestion to take")?;
    state.spec = Some(link);
    state.spec_detect = None;
    Ok(())
}

/// The person turned the suggestion down.
pub fn dismiss(state: &mut AgentSessionState, now: u64) {
    let d = record(state, now);
    d.state = DetectState::Dismissed;
    d.suggestion = None;
}

/// Undo an automatic link: the session is unlinked again, and the link it had
/// is offered back as a suggestion, so a wrong undo is one click to redo.
pub fn undo(state: &mut AgentSessionState, now: u64) -> Result<(), String> {
    if state.spec_detect.as_ref().map(|d| d.state) != Some(DetectState::Linked) {
        return Err("this link was not made automatically".into());
    }
    let link = state.spec.take();
    let d = record(state, now);
    d.state = DetectState::Dismissed;
    d.suggestion = link;
    Ok(())
}

/// The person linked the session, or unlinked it (`None`). Either way nothing
/// runs again on its own.
pub fn set_by_person(state: &mut AgentSessionState, link: Option<SpecLink>, now: u64) {
    match link {
        Some(mut link) => {
            if link.source.is_none() {
                link.source = Some("you".into());
            }
            state.spec = Some(link);
            state.spec_detect = None;
        }
        None => {
            state.spec = None;
            let d = record(state, now);
            d.state = DetectState::Dismissed;
            d.suggestion = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev() -> Evidence {
        Evidence::default()
    }

    #[test]
    fn spec_branches_and_worktrees_name_their_change() {
        assert_eq!(change_in_branch("spec/add-login").as_deref(), Some("add-login"));
        assert_eq!(change_in_branch("origin/spec/add-login").as_deref(), Some("add-login"));
        assert_eq!(change_in_branch("feature/spec-add-login"), None);
        assert_eq!(change_in_branch("spec/Not Kebab"), None);
        assert_eq!(
            change_in_path("/r/webapp/.claude/worktrees/spec-add-login").as_deref(),
            Some("add-login")
        );
        assert_eq!(change_in_path("/r/spec-add-login"), None);
    }

    #[test]
    fn ticket_keys_come_out_of_branch_names_and_text() {
        assert_eq!(ticket_in_branch("eng-5053-add-login").as_deref(), Some("ENG-5053"));
        assert_eq!(ticket_in_branch("alice/ENG-5053").as_deref(), Some("ENG-5053"));
        assert_eq!(ticket_in_branch("feature/eng-12_x").as_deref(), Some("ENG-12"));
        assert_eq!(ticket_in_branch("main"), None);
        assert_eq!(ticket_in_branch("eng-5053x"), None);
        assert_eq!(
            tickets_in_text("Fixes ENG-12 and https://linear.app/n/issue/ENG-7/x; not eng-3"),
            vec!["ENG-12".to_string(), "ENG-7".to_string()]
        );
        assert_eq!(tickets_in_text("UTF-8 is not ok-ish"), vec!["UTF-8".to_string()]);
    }

    #[test]
    fn the_change_most_files_touch_wins_and_the_archive_is_skipped() {
        let files = [
            "openspec/changes/archive/2026-01-01-old/tasks.md",
            "openspec/changes/b/tasks.md",
            "openspec/changes/a/proposal.md",
            "openspec/changes/a/tasks.md",
            "src/main.rs",
        ]
        .map(String::from);
        assert_eq!(change_in_files(&files).as_deref(), Some("a"));
        assert_eq!(change_in_files(&["src/x.rs".to_string()]), None);
    }

    #[test]
    fn a_spec_branch_outranks_everything_else() {
        let e = Evidence {
            branches: vec!["eng-1-x".into(), "spec/add-login".into()],
            tasks: vec!["ENG-2".into()],
            files: vec!["openspec/changes/other/tasks.md".into()],
            ..ev()
        };
        let mut asked = 0;
        let link = detect(&e, &mut |_| {
            asked += 1;
            None
        })
        .unwrap();
        assert_eq!(link.change.as_deref(), Some("add-login"));
        assert_eq!(link.source.as_deref(), Some("branch spec/add-login"));
        assert_eq!(asked, 0, "no ticket is looked up once a branch names the change");
    }

    #[test]
    fn a_linked_task_outranks_a_branch_ticket_and_files() {
        let e = Evidence {
            branches: vec!["eng-9-x".into()],
            tasks: vec!["ENG-2".into()],
            files: vec!["openspec/changes/other/tasks.md".into()],
            ..ev()
        };
        let link = detect(&e, &mut |key| {
            Some(TicketSpec {
                change: Some(format!("change-of-{}", key.to_lowercase())),
                project: Some("Login".into()),
                title: None,
            })
        })
        .unwrap();
        assert_eq!(link.change.as_deref(), Some("change-of-eng-2"));
        assert_eq!(link.ticket.as_deref(), Some("ENG-2"));
        assert_eq!(link.linear_project.as_deref(), Some("Login"));
        assert_eq!(link.source.as_deref(), Some("ticket ENG-2"));
    }

    #[test]
    fn a_branch_ticket_is_looked_up_and_files_come_after_it() {
        let e = Evidence {
            branches: vec!["eng-5053-add-login".into()],
            files: vec!["openspec/changes/other/tasks.md".into()],
            ..ev()
        };
        let link = detect(&e, &mut |key| {
            (key == "ENG-5053").then(|| TicketSpec {
                change: Some("add-login".into()),
                ..Default::default()
            })
        })
        .unwrap();
        assert_eq!(link.change.as_deref(), Some("add-login"));
        assert_eq!(link.source.as_deref(), Some("ticket ENG-5053, from the branch"));

        let link = detect(&e, &mut |_| None).unwrap();
        assert_eq!(link.change.as_deref(), Some("other"));
    }

    #[test]
    fn pull_requests_then_a_bare_project_are_the_last_resort() {
        let e = Evidence {
            prs: vec!["Add login\n\nPart of OpenSpec change `add-login`.".into()],
            ..ev()
        };
        assert_eq!(detect(&e, &mut |_| None).unwrap().change.as_deref(), Some("add-login"));

        let e = Evidence {
            prs: vec!["Fixes ENG-7".into()],
            ..ev()
        };
        let link = detect(&e, &mut |_| {
            Some(TicketSpec {
                project: Some("Billing".into()),
                title: Some("Fix invoices".into()),
                ..Default::default()
            })
        })
        .unwrap();
        assert_eq!(link.change, None);
        assert_eq!(link.ticket.as_deref(), Some("ENG-7"));
        assert_eq!(link.linear_project.as_deref(), Some("Billing"));
        assert_eq!(link.title.as_deref(), Some("Fix invoices"));

        assert_eq!(detect(&ev(), &mut |_| None), None);
    }

    #[test]
    fn each_ticket_is_looked_up_once() {
        let e = Evidence {
            branches: vec!["eng-1-x".into()],
            tasks: vec!["ENG-1".into()],
            prs: vec!["ENG-1".into()],
            ..ev()
        };
        let mut asked = 0;
        assert_eq!(
            detect(&e, &mut |_| {
                asked += 1;
                None
            }),
            None
        );
        assert_eq!(asked, 1);
    }

    #[test]
    fn the_answer_is_the_last_json_object_in_the_output() {
        let out = "Looking at {the branch}...\n```json\n{\"change\": \"add-login\", \"confidence\": 0.9, \"reason\": \"branch {x}\"}\n```";
        let a = parse_answer(out).unwrap();
        assert_eq!(a.change.as_deref(), Some("add-login"));
        assert!((a.confidence - 0.9).abs() < f32::EPSILON);
        assert_eq!(parse_answer("no idea"), None);
    }

    #[test]
    fn confidence_decides_link_suggest_or_nothing() {
        let a = |c: f32| ClassifierAnswer {
            change: Some("add-login".into()),
            confidence: c,
            ..Default::default()
        };
        let known = vec!["add-login".to_string()];
        assert!(matches!(verdict(&a(0.9), &known), Verdict::Link(_)));
        assert!(matches!(verdict(&a(85.0), &known), Verdict::Link(_)));
        assert!(matches!(verdict(&a(0.5), &known), Verdict::Suggest(_)));
        assert_eq!(verdict(&a(0.2), &known), Verdict::Nothing);
        // A change okena does not know is at most a suggestion.
        assert!(matches!(verdict(&a(0.99), &["other".into()]), Verdict::Suggest(_)));
        // Nothing named is nothing, however sure.
        let empty = ClassifierAnswer {
            change: Some("null".into()),
            confidence: 1.0,
            ..Default::default()
        };
        assert_eq!(verdict(&empty, &known), Verdict::Nothing);
    }

    #[test]
    fn an_automatic_link_can_be_undone_and_offered_back() {
        let mut s = AgentSessionState::default();
        assert!(should_detect(Some(&s)));
        begin(&mut s, 1);
        assert!(!should_detect(Some(&s)));
        found(&mut s, Some(SpecLink::to_change("add-login")), 2);
        assert_eq!(s.spec_detect.as_ref().unwrap().state, DetectState::Linked);
        undo(&mut s, 3).unwrap();
        assert_eq!(s.spec, None);
        let d = s.spec_detect.as_ref().unwrap();
        assert_eq!(d.state, DetectState::Dismissed);
        assert_eq!(d.suggestion.as_ref().unwrap().change.as_deref(), Some("add-login"));
        accept(&mut s).unwrap();
        assert_eq!(s.spec.as_ref().unwrap().change.as_deref(), Some("add-login"));
        assert!(undo(&mut s, 4).is_err(), "a link the person took is not undone");
    }

    #[test]
    fn a_guess_never_replaces_a_link() {
        let mut s = AgentSessionState {
            spec: Some(SpecLink::to_change("mine")),
            ..Default::default()
        };
        found(&mut s, Some(SpecLink::to_change("guess")), 1);
        assert_eq!(s.spec.as_ref().unwrap().change.as_deref(), Some("mine"));
        let a = ClassifierAnswer {
            change: Some("guess".into()),
            confidence: 0.95,
            ..Default::default()
        };
        classified(&mut s, Some(&a), &[], 2);
        assert_eq!(s.spec.as_ref().unwrap().change.as_deref(), Some("mine"));
        assert_eq!(s.spec_detect.as_ref().unwrap().state, DetectState::Suggested);
    }

    #[test]
    fn the_classifier_links_suggests_or_finds_nothing() {
        let mut s = AgentSessionState::default();
        begin(&mut s, 1);
        found(&mut s, None, 2);
        assert_eq!(s.spec_detect.as_ref().unwrap().state, DetectState::Running);
        let a = ClassifierAnswer {
            change: Some("add-login".into()),
            confidence: 0.6,
            reason: Some("the brief".into()),
            ..Default::default()
        };
        classified(&mut s, Some(&a), &[], 3);
        let d = s.spec_detect.clone().unwrap();
        assert_eq!(d.state, DetectState::Suggested);
        assert_eq!(d.confidence, Some(60));
        assert!(d.classified);
        dismiss(&mut s, 4);
        assert_eq!(s.spec_detect.as_ref().unwrap().state, DetectState::Dismissed);
        assert_eq!(s.spec, None);

        let mut s = AgentSessionState::default();
        classified(&mut s, None, &[], 1);
        assert_eq!(s.spec_detect.as_ref().unwrap().state, DetectState::NotFound);
        // After the classifier ran, an empty first pass is "not found".
        found(&mut s, None, 2);
        assert_eq!(s.spec_detect.as_ref().unwrap().state, DetectState::NotFound);
    }

    #[test]
    fn a_person_links_and_unlinks() {
        let mut s = AgentSessionState::default();
        set_by_person(&mut s, Some(SpecLink::to_change("x")), 1);
        assert_eq!(s.spec.as_ref().unwrap().source.as_deref(), Some("you"));
        assert_eq!(s.spec_detect, None);
        set_by_person(&mut s, None, 2);
        assert_eq!(s.spec, None);
        assert!(!should_detect(Some(&s)), "an unlinked session is not re-detected on its own");
    }
}
