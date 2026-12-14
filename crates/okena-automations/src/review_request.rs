//! Getting a PR reviewed by hand: who to offer, best first, and who a click
//! asks.
//!
//! A PR card's `review required` chip opens a picker. Its people come from
//! one GraphQL read ([`REVIEW_QUERY`]): GitHub's suggested reviewers for the
//! PR, then the loop's rotation (`automations.loops.merge.reviewers`, its next
//! login first), then people who reviewed the repository's recently merged
//! PRs. The author is never offered (GitHub refuses it), and nobody twice.
//!
//! A click asks one of them, or with no one picked [`choose`] decides: a
//! reviewer already requested is followed, else the rotation's next login,
//! else the best candidate. The daemon then raises the session's loop to
//! `merged` and records the reviewer on it (`loops::adopt_reviewer`), so the
//! rotation asks nobody else. See `docs/reference/automations.md#loops`.

use okena_core::agent_loop::{ReviewCandidate, ReviewCandidates, ReviewerSource};
use okena_core::api::PrState;

use crate::config::LoopsConfig;
use crate::loops::next_in_rotation;

/// Recent reviewers offered at most, after the others.
pub const RECENT_KEPT: usize = 5;

/// What the picker needs of a PR and its repository, in one request.
pub const REVIEW_QUERY: &str = r#"
query ReviewCandidates($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      number url state isDraft
      author { login }
      reviewRequests(first: 20) { nodes { requestedReviewer { __typename ... on User { login name } } } }
      suggestedReviewers { isAuthor reviewer { login name } }
    }
    pullRequests(last: 15, states: MERGED) { nodes {
      reviews(first: 10) { nodes { author { __typename login ... on User { name } } } }
    } }
  }
}"#;

/// A PR as [`REVIEW_QUERY`] reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewFacts {
    pub number: u32,
    pub url: String,
    pub state: PrState,
    pub draft: bool,
    pub author: String,
    /// Users whose review is requested and not yet given (teams left out).
    pub requested: Vec<Person>,
    /// GitHub's suggestions, in its order.
    pub suggested: Vec<Person>,
    /// Authors of the recent merged PRs' reviews, one entry per review,
    /// oldest PR first. Bots left out.
    pub recent: Vec<Person>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Person {
    pub login: String,
    pub name: Option<String>,
}

/// [`ReviewFacts`] from the answer to [`REVIEW_QUERY`]; `None` when the PR
/// is not there.
pub fn parse_review_facts(answer: &serde_json::Value) -> Option<ReviewFacts> {
    let repo = answer.pointer("/data/repository")?;
    let pr = repo.get("pullRequest").filter(|p| !p.is_null())?;
    let s = |v: &serde_json::Value, key: &str| {
        v.get(key)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    };
    let draft = pr.get("isDraft").and_then(|v| v.as_bool()).unwrap_or(false);
    let state = match s(pr, "state").as_str() {
        "MERGED" => PrState::Merged,
        "CLOSED" => PrState::Closed,
        _ if draft => PrState::Draft,
        _ => PrState::Open,
    };
    let nodes = |v: &serde_json::Value, path: &str| {
        v.pointer(path)
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default()
    };
    let person = |v: &serde_json::Value| {
        let login = s(v, "login");
        (!login.is_empty()).then(|| Person {
            login,
            name: v
                .get("name")
                .and_then(|n| n.as_str())
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(str::to_string),
        })
    };
    let is_user =
        |v: &serde_json::Value| v.get("__typename").and_then(|t| t.as_str()) == Some("User");

    let requested = nodes(pr, "/reviewRequests/nodes")
        .iter()
        .filter_map(|n| n.get("requestedReviewer"))
        .filter(|r| is_user(r))
        .filter_map(person)
        .collect();
    let suggested = nodes(pr, "/suggestedReviewers")
        .iter()
        .filter(|n| n.get("isAuthor").and_then(|a| a.as_bool()) != Some(true))
        .filter_map(|n| n.get("reviewer"))
        .filter_map(person)
        .collect();
    let recent = nodes(repo, "/pullRequests/nodes")
        .iter()
        .flat_map(|p| nodes(p, "/reviews/nodes"))
        .filter_map(|r| r.get("author").cloned())
        .filter(is_user)
        .filter_map(|a| person(&a))
        .collect();
    Some(ReviewFacts {
        number: pr.get("number").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
        url: s(pr, "url"),
        state,
        draft,
        author: pr
            .pointer("/author/login")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        requested,
        suggested,
        recent,
    })
}

/// Whether `login` is a GitHub user login: letters, digits and single
/// hyphens, not at either end. Anything else never reaches `gh`.
pub fn valid_login(login: &str) -> bool {
    !login.is_empty()
        && login.len() <= 39
        && !login.starts_with('-')
        && !login.ends_with('-')
        && !login.contains("--")
        && login.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Why nothing can be asked on this machine, or `None` when a loop can run:
/// `automations.enabled` pauses every loop, `loops.enabled` refuses one.
pub fn unavailable(automations_enabled: bool, loops: &LoopsConfig) -> Option<String> {
    if !automations_enabled {
        Some("Automations are turned off on this machine (automations.enabled), so no loop can carry the PR to merge.".into())
    } else if !loops.enabled {
        Some("Loops are turned off on this machine (automations.loops.enabled), so no loop can carry the PR to merge.".into())
    } else {
        None
    }
}

/// Everyone the picker offers, best first: GitHub's suggestions, then the
/// rotation from its next login on, then recent reviewers by how often they
/// reviewed (at most [`RECENT_KEPT`]). The author and blanks are left out,
/// and each login comes once (any case), where it ranks best, with the first
/// name found for it.
pub fn candidates(
    facts: &ReviewFacts,
    rotation_list: &[String],
    rotation: usize,
) -> Vec<ReviewCandidate> {
    let mut out: Vec<ReviewCandidate> = Vec::new();
    let requested = |login: &str| {
        facts
            .requested
            .iter()
            .any(|r| r.login.eq_ignore_ascii_case(login))
    };
    let add = |out: &mut Vec<ReviewCandidate>, login: &str, name: Option<&String>, source| {
        let login = login.trim();
        if login.is_empty() || login.eq_ignore_ascii_case(&facts.author) {
            return;
        }
        if let Some(seen) = out.iter_mut().find(|c| c.login.eq_ignore_ascii_case(login)) {
            if seen.name.is_none() {
                seen.name = name.cloned();
            }
            return;
        }
        out.push(ReviewCandidate {
            login: login.to_string(),
            name: name.cloned(),
            source,
            requested: requested(login),
        });
    };

    for p in &facts.suggested {
        add(
            &mut out,
            &p.login,
            p.name.as_ref(),
            ReviewerSource::Suggested,
        );
    }

    // The rotation from the login it asks next, so "next" leads.
    let rotating: Vec<&String> = rotation_list
        .iter()
        .filter(|r| !r.trim().is_empty() && !r.trim().eq_ignore_ascii_case(&facts.author))
        .collect();
    if !rotating.is_empty() {
        let start = rotation % rotating.len();
        for i in 0..rotating.len() {
            let login = rotating[(start + i) % rotating.len()];
            let name = names(facts, login);
            add(&mut out, login, name.as_ref(), ReviewerSource::Rotation);
        }
    }

    // Recent reviewers, most reviews first, then the newest first.
    let mut tally: Vec<(String, usize, usize, Option<String>)> = Vec::new();
    for (at, p) in facts.recent.iter().enumerate() {
        match tally
            .iter_mut()
            .find(|t| t.0.eq_ignore_ascii_case(&p.login))
        {
            Some(t) => {
                t.1 += 1;
                t.2 = at;
                if t.3.is_none() {
                    t.3 = p.name.clone();
                }
            }
            None => tally.push((p.login.clone(), 1, at, p.name.clone())),
        }
    }
    tally.sort_by(|a, b| b.1.cmp(&a.1).then(b.2.cmp(&a.2)));
    let before = out.len();
    for (login, _, _, name) in tally {
        if out.len() - before >= RECENT_KEPT {
            break;
        }
        add(&mut out, &login, name.as_ref(), ReviewerSource::Recent);
    }
    out
}

/// A name GitHub gave `login` anywhere in the read.
fn names(facts: &ReviewFacts, login: &str) -> Option<String> {
    facts
        .requested
        .iter()
        .chain(&facts.suggested)
        .chain(&facts.recent)
        .find(|p| p.login.eq_ignore_ascii_case(login.trim()))
        .and_then(|p| p.name.clone())
}

/// Who a click with nobody picked asks: the reviewer already requested
/// (asking another is not what "next" means), else the rotation's next
/// login, else the best candidate.
pub fn default_reviewer(
    facts: &ReviewFacts,
    rotation_list: &[String],
    rotation: usize,
    offered: &[ReviewCandidate],
) -> Option<String> {
    facts
        .requested
        .iter()
        .map(|p| p.login.clone())
        .find(|l| !l.eq_ignore_ascii_case(&facts.author))
        .or_else(|| next_in_rotation(rotation_list, &facts.author, rotation))
        .or_else(|| offered.first().map(|c| c.login.clone()))
}

/// The picker's answer for a PR.
pub fn picker(
    facts: &ReviewFacts,
    config: &LoopsConfig,
    automations_enabled: bool,
    rotation: usize,
) -> ReviewCandidates {
    let offered = candidates(facts, &config.merge.reviewers, rotation);
    ReviewCandidates {
        pr_url: facts.url.clone(),
        number: facts.number,
        draft: facts.draft,
        author: facts.author.clone(),
        requested: facts.requested.iter().map(|p| p.login.clone()).collect(),
        default_reviewer: default_reviewer(facts, &config.merge.reviewers, rotation, &offered),
        candidates: offered,
        unavailable: unavailable(automations_enabled, config),
    }
}

/// What a click does on GitHub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub login: String,
    /// `gh pr ready` first: a draft is not asked to anyone.
    pub mark_ready: bool,
    /// `gh pr edit --add-reviewer`; false when they are requested already.
    pub request: bool,
    /// The rotation's next login was taken: move the shared cursor on, as
    /// the loop would have.
    pub advance_rotation: bool,
}

/// Decide a click: `asked` is the person picked, `None` for "Next in
/// rotation". An error says why nothing can be done.
pub fn choose(
    facts: &ReviewFacts,
    rotation_list: &[String],
    rotation: usize,
    asked: Option<&str>,
) -> Result<Choice, String> {
    match facts.state {
        PrState::Merged => return Err(format!("PR #{} is merged already", facts.number)),
        PrState::Closed => return Err(format!("PR #{} is closed", facts.number)),
        PrState::Open | PrState::Draft => {}
    }
    let login = match asked.map(str::trim).filter(|l| !l.is_empty()) {
        Some(login) => login.trim_start_matches('@').to_string(),
        None => {
            let offered = candidates(facts, rotation_list, rotation);
            default_reviewer(facts, rotation_list, rotation, &offered).ok_or_else(|| {
                "nobody to ask: pick a reviewer, or list some in automations.loops.merge.reviewers"
                    .to_string()
            })?
        }
    };
    if !valid_login(&login) {
        return Err(format!("`{login}` is not a GitHub login"));
    }
    if login.eq_ignore_ascii_case(&facts.author) {
        return Err(format!(
            "@{login} opened this PR, and GitHub does not let an author review their own PR"
        ));
    }
    let request = !facts
        .requested
        .iter()
        .any(|p| p.login.eq_ignore_ascii_case(&login));
    let advance_rotation = request
        && next_in_rotation(rotation_list, &facts.author, rotation)
            .is_some_and(|next| next.eq_ignore_ascii_case(&login));
    Ok(Choice {
        login,
        mark_ready: facts.state == PrState::Draft,
        request,
        advance_rotation,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(login: &str, name: Option<&str>) -> Person {
        Person {
            login: login.into(),
            name: name.map(Into::into),
        }
    }

    fn facts() -> ReviewFacts {
        ReviewFacts {
            number: 42,
            url: "https://github.com/acme/widgets/pull/42".into(),
            state: PrState::Open,
            draft: false,
            author: "agent-bot".into(),
            requested: vec![],
            suggested: vec![person("carol", Some("Carol C")), person("dave", None)],
            recent: vec![
                person("erin", None),
                person("bob", Some("Bob B")),
                person("erin", Some("Erin E")),
                person("agent-bot", None),
                person("frank", None),
            ],
        }
    }

    fn rotation() -> Vec<String> {
        vec!["alice".into(), "bob".into(), "Carol".into()]
    }

    fn logins(c: &[ReviewCandidate]) -> Vec<(&str, ReviewerSource)> {
        c.iter().map(|c| (c.login.as_str(), c.source)).collect()
    }

    #[test]
    fn the_picker_orders_suggested_then_rotation_from_next_then_recent() {
        use ReviewerSource::*;
        let c = candidates(&facts(), &rotation(), 1);
        assert_eq!(
            logins(&c),
            [
                ("carol", Suggested),
                ("dave", Suggested),
                // From the next login (bob), wrapping; carol is offered already.
                ("bob", Rotation),
                ("alice", Rotation),
                // erin reviewed twice; bob is offered already; the author never.
                ("erin", Recent),
                ("frank", Recent),
            ]
        );
        assert_eq!(c[0].name.as_deref(), Some("Carol C"));
        assert_eq!(c[2].name.as_deref(), Some("Bob B"), "names found anywhere");
        assert_eq!(c[4].name.as_deref(), Some("Erin E"));
    }

    #[test]
    fn the_author_is_never_offered_and_requested_ones_are_marked() {
        let mut f = facts();
        f.author = "carol".into();
        f.requested = vec![person("dave", None)];
        let c = candidates(&f, &rotation(), 0);
        assert!(c.iter().all(|c| !c.login.eq_ignore_ascii_case("carol")));
        assert!(c.iter().find(|c| c.login == "dave").unwrap().requested);
        assert!(!c.iter().find(|c| c.login == "alice").unwrap().requested);
    }

    #[test]
    fn recent_reviewers_are_capped() {
        let mut f = facts();
        f.suggested.clear();
        f.recent = (0..9).map(|i| person(&format!("r{i}"), None)).collect();
        let c = candidates(&f, &[], 0);
        assert_eq!(c.len(), RECENT_KEPT);
    }

    #[test]
    fn next_in_rotation_follows_a_requested_reviewer_first() {
        let f = facts();
        let offered = candidates(&f, &rotation(), 0);
        assert_eq!(
            default_reviewer(&f, &rotation(), 0, &offered).as_deref(),
            Some("alice")
        );
        let mut requested = facts();
        requested.requested = vec![person("dave", None)];
        assert_eq!(
            default_reviewer(&requested, &rotation(), 0, &offered).as_deref(),
            Some("dave")
        );
        // No rotation: the best candidate.
        assert_eq!(
            default_reviewer(&f, &[], 0, &candidates(&f, &[], 0)).as_deref(),
            Some("carol")
        );
    }

    #[test]
    fn a_click_asks_once_and_moves_the_rotation_only_for_its_next() {
        let f = facts();
        let next = choose(&f, &rotation(), 0, None).unwrap();
        assert_eq!(
            next,
            Choice {
                login: "alice".into(),
                mark_ready: false,
                request: true,
                advance_rotation: true,
            }
        );
        let picked = choose(&f, &rotation(), 0, Some("@dave")).unwrap();
        assert_eq!(picked.login, "dave");
        assert!(picked.request && !picked.advance_rotation);

        let mut asked = facts();
        asked.requested = vec![person("Alice", None)];
        let again = choose(&asked, &rotation(), 0, Some("alice")).unwrap();
        assert!(!again.request, "already requested: nobody asked twice");
        assert!(!again.advance_rotation);
    }

    #[test]
    fn a_draft_is_made_ready_and_a_finished_pr_refused() {
        let mut f = facts();
        f.state = PrState::Draft;
        f.draft = true;
        assert!(choose(&f, &rotation(), 0, Some("bob")).unwrap().mark_ready);
        f.state = PrState::Merged;
        assert!(choose(&f, &rotation(), 0, Some("bob")).is_err());
        f.state = PrState::Closed;
        assert!(choose(&f, &rotation(), 0, Some("bob")).is_err());
    }

    #[test]
    fn bad_logins_and_the_author_are_refused() {
        let f = facts();
        assert!(choose(&f, &rotation(), 0, Some("--add-assignee")).is_err());
        assert!(choose(&f, &rotation(), 0, Some("a b")).is_err());
        assert!(choose(&f, &rotation(), 0, Some("Agent-Bot")).is_err());
        assert!(
            choose(&f, &[], 0, None).is_ok(),
            "falls back to a suggestion"
        );
        let mut nobody = facts();
        nobody.suggested.clear();
        nobody.recent.clear();
        assert!(choose(&nobody, &[], 0, None).is_err());
        assert!(valid_login("bob-2"));
        assert!(!valid_login("-bob") && !valid_login("bob-") && !valid_login("b--b"));
    }

    #[test]
    fn unavailable_says_which_switch_is_off() {
        let mut loops = LoopsConfig::default();
        assert!(unavailable(true, &loops).is_none());
        assert!(
            unavailable(false, &loops)
                .unwrap()
                .contains("automations.enabled")
        );
        loops.enabled = false;
        assert!(unavailable(true, &loops).unwrap().contains("loops.enabled"));
    }

    #[test]
    fn the_picker_answer_carries_draft_requested_and_default() {
        let mut f = facts();
        f.draft = true;
        f.requested = vec![person("dave", None)];
        let mut config = LoopsConfig::default();
        config.merge.reviewers = rotation();
        let p = picker(&f, &config, true, 2);
        assert!(p.draft);
        assert_eq!(p.requested, ["dave"]);
        assert_eq!(p.default_reviewer.as_deref(), Some("dave"));
        assert_eq!(p.number, 42);
        assert!(p.unavailable.is_none());
    }

    #[test]
    fn facts_are_read_from_the_graphql_answer() {
        let answer = serde_json::json!({ "data": { "repository": {
            "pullRequest": {
                "number": 42, "url": "https://github.com/acme/widgets/pull/42",
                "state": "OPEN", "isDraft": true,
                "author": { "login": "agent-bot" },
                "reviewRequests": { "nodes": [
                    { "requestedReviewer": { "__typename": "User", "login": "bob", "name": "Bob B" } },
                    { "requestedReviewer": { "__typename": "Team" } }
                ] },
                "suggestedReviewers": [
                    { "isAuthor": false, "reviewer": { "login": "carol", "name": "" } },
                    { "isAuthor": true, "reviewer": { "login": "agent-bot", "name": null } }
                ]
            },
            "pullRequests": { "nodes": [
                { "reviews": { "nodes": [
                    { "author": { "__typename": "User", "login": "erin", "name": "Erin E" } },
                    { "author": { "__typename": "Bot", "login": "review-bot" } }
                ] } },
                { "reviews": { "nodes": [] } }
            ] }
        } } });
        let f = parse_review_facts(&answer).unwrap();
        assert_eq!(f.number, 42);
        assert_eq!(f.state, PrState::Draft);
        assert!(f.draft);
        assert_eq!(f.author, "agent-bot");
        assert_eq!(f.requested, [person("bob", Some("Bob B"))]);
        assert_eq!(f.suggested, [person("carol", None)]);
        assert_eq!(f.recent, [person("erin", Some("Erin E"))]);

        let gone = serde_json::json!({ "data": { "repository": { "pullRequest": null } } });
        assert!(parse_review_facts(&gone).is_none());
        let merged = serde_json::json!({ "data": { "repository": {
            "pullRequest": { "number": 1, "state": "MERGED", "isDraft": false }
        } } });
        let f = parse_review_facts(&merged).unwrap();
        assert_eq!(f.state, PrState::Merged);
        assert!(f.suggested.is_empty() && f.recent.is_empty());
    }
}
