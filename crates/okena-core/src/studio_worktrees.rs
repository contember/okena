//! A studio's worktrees, compact: one "Worktrees (N)" card per repository
//! instead of a card per checkout, each worktree a dense row.
//!
//! Shared by the agent studio and the project studio. Pure: which rows show,
//! in what order, what folds behind "N older", what the person hid and how
//! big the card gets are decided here; the client only passes the facts, the
//! hidden ids it keeps, and carries out the actions.
//!
//! See `docs/reference/agent-studio.md#worktrees`.

use crate::agent_studio::{NodeKind, NodeRow, StudioAction, StudioNode, Tone};
use crate::api::PrState;

/// One checkout, as the client's mirror knows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorktreeFacts {
    /// The client's id for the checkout, which its actions take.
    pub project_id: String,
    pub name: String,
    /// The repository it belongs to.
    pub repo: Option<String>,
    pub branch: Option<String>,
    /// Its last meaningful activity, Unix millis: orders the rows.
    pub last_activity_ms: Option<u64>,
    /// How long ago that was, pre-formatted ([`age`]).
    pub age: Option<String>,
    /// Uncommitted changes in it.
    pub dirty: bool,
    /// Commits not yet pushed.
    pub unpushed: Option<usize>,
    /// Its branch's PR, when the mirror has read it.
    pub pr: Option<(u32, PrState)>,
    /// Whose it is, when the studio has several agents: a ticket key.
    pub owner: Option<String>,
}

/// How many worktrees a card shows before the rest fold behind "N older".
pub const RECENT: usize = 4;
/// Most worktrees an opened card lists; past it, a "+N more" line.
pub const OPEN_MAX_ROWS: usize = 16;

/// The id of the worktrees card for `repo`: one card when the worktrees all
/// share a repository (or say none), else one per repository.
pub fn card_id(repo: Option<&str>) -> String {
    match repo {
        Some(r) => format!("worktrees:{r}"),
        None => "worktrees".to_string(),
    }
}

/// How long ago `then_ms` was at `now_ms`, in a word: `now`, `5m`, `3h`,
/// `2d`, `6w`.
pub fn age(now_ms: u64, then_ms: u64) -> String {
    let s = now_ms.saturating_sub(then_ms) / 1000;
    match s {
        0..60 => "now".into(),
        60..3_600 => format!("{}m", s / 60),
        3_600..86_400 => format!("{}h", s / 3_600),
        86_400..1_209_600 => format!("{}d", s / 86_400),
        _ => format!("{}w", s / 604_800),
    }
}

/// Most recent first; never-active last; then by name, so the order holds
/// between refreshes.
pub fn by_recency(worktrees: &[WorktreeFacts]) -> Vec<&WorktreeFacts> {
    let mut out: Vec<&WorktreeFacts> = worktrees.iter().collect();
    out.sort_by(|a, b| {
        b.last_activity_ms
            .cmp(&a.last_activity_ms)
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

/// The worktrees grouped into cards: one group, keyed `None`, when they all
/// share one repository; else one per repository, in order of their most
/// recent worktree. Each group most recent first.
pub fn groups(worktrees: &[WorktreeFacts]) -> Vec<(Option<String>, Vec<&WorktreeFacts>)> {
    let ordered = by_recency(worktrees);
    let mut repos: Vec<Option<&str>> = Vec::new();
    for w in &ordered {
        if !repos.contains(&w.repo.as_deref()) {
            repos.push(w.repo.as_deref());
        }
    }
    if repos.len() <= 1 {
        return if ordered.is_empty() {
            Vec::new()
        } else {
            vec![(None, ordered)]
        };
    }
    repos
        .into_iter()
        .map(|repo| {
            let rows = ordered
                .iter()
                .copied()
                .filter(|w| w.repo.as_deref() == repo)
                .collect();
            (Some(repo.unwrap_or("other").to_string()), rows)
        })
        .collect()
}

/// What one card shows, before it is rows.
#[derive(Clone, Debug, PartialEq)]
pub struct Split<'a> {
    /// Shown while the card is shut: the [`RECENT`] most recent not hidden.
    pub recent: Vec<&'a WorktreeFacts>,
    /// Folded behind "N older", listed while the card is open.
    pub older: Vec<&'a WorktreeFacts>,
    /// Hidden by the person; counted, never listed until shown again.
    pub hidden: Vec<&'a WorktreeFacts>,
}

/// Split a card's worktrees (most recent first) into what shows, what
/// folds and what is hidden.
pub fn split<'a>(group: &[&'a WorktreeFacts], hidden: &[String]) -> Split<'a> {
    let (gone, shown): (Vec<&WorktreeFacts>, Vec<&WorktreeFacts>) = group
        .iter()
        .copied()
        .partition(|w| hidden.contains(&w.project_id));
    let cut = shown.len().min(RECENT);
    Split {
        recent: shown[..cut].to_vec(),
        older: shown[cut..].to_vec(),
        hidden: gone,
    }
}

fn pr_words(state: &PrState) -> (&'static str, Tone) {
    match state {
        PrState::Open => ("open", Tone::Live),
        PrState::Draft => ("draft", Tone::Muted),
        PrState::Merged => ("merged", Tone::Good),
        PrState::Closed => ("closed", Tone::Muted),
    }
}

/// One worktree's line: the branch, then — quieter, on the right — its repo
/// when the card mixes them, whose it is, its PR, `●` for uncommitted
/// changes, `↑N` unpushed, and how long since it was active. A click focuses
/// it; **Diff** and **Hide** sit at the end of the line.
pub fn row(w: &WorktreeFacts, show_repo: bool) -> NodeRow {
    let mut detail: Vec<String> = Vec::new();
    if show_repo && let Some(r) = &w.repo {
        detail.push(r.clone());
    }
    if let Some(o) = &w.owner {
        detail.push(o.clone());
    }
    let mut tone = Tone::Muted;
    if let Some((n, state)) = &w.pr {
        let (word, t) = pr_words(state);
        detail.push(format!("#{n} {word}"));
        tone = t;
    }
    if w.dirty {
        detail.push("●".into());
        if tone == Tone::Muted {
            tone = Tone::Warn;
        }
    }
    if let Some(n) = w.unpushed.filter(|n| *n > 0) {
        detail.push(format!("↑{n}"));
    }
    if let Some(a) = &w.age {
        detail.push(a.clone());
    }
    let mut row = NodeRow::new(w.branch.clone().unwrap_or_else(|| w.name.clone()))
        .tone(tone)
        .action(StudioAction::FocusProject(w.project_id.clone()));
    if !detail.is_empty() {
        row = row.detail(detail.join(" · "));
    }
    row.buttons = vec![
        ("Diff".into(), StudioAction::OpenDiff(w.project_id.clone())),
        (
            "Hide".into(),
            StudioAction::HideWorktrees(vec![w.project_id.clone()]),
        ),
    ];
    row
}

fn ids(ws: &[&WorktreeFacts]) -> Vec<String> {
    ws.iter().map(|w| w.project_id.clone()).collect()
}

/// The card for one group: "Worktrees (N)", N the worktrees not hidden.
///
/// Shut, it lists the [`RECENT`] most recent and a "N older" line that
/// opens it ([`crate::agent_studio::StudioGraph::opened`]); open, every
/// one not hidden (up to [`OPEN_MAX_ROWS`]) and "Show fewer". "N hidden ·
/// show" brings back what the person hid. **Hide older** hides all but the
/// most recent. The card's own click opens or shuts it when there is
/// anything folded, else focuses its one worktree.
pub fn card(repo: Option<&str>, group: &[&WorktreeFacts], hidden: &[String]) -> StudioNode {
    let id = card_id(repo);
    let s = split(group, hidden);
    let shown = s.recent.len() + s.older.len();
    let mut node = StudioNode::new(&id, NodeKind::Worktree, format!("Worktrees ({shown})"));
    node.compact = true;
    node.subtitle = match (repo, s.hidden.len()) {
        (Some(r), 0) => Some(r.to_string()),
        (Some(r), h) => Some(format!("{r} · {h} hidden")),
        (None, 0) => None,
        (None, h) => Some(format!("{h} hidden")),
    };
    let mixed = repo.is_none()
        && group
            .iter()
            .filter_map(|w| w.repo.as_deref())
            .any(|r| Some(r) != group.first().and_then(|w| w.repo.as_deref()));
    let toggle = StudioAction::Toggle(id.clone());
    let hidden_row = (!s.hidden.is_empty()).then(|| {
        NodeRow::new(format!("{} hidden · show", s.hidden.len()))
            .tone(Tone::Accent)
            .action(StudioAction::ShowWorktrees(ids(&s.hidden)))
    });

    node.rows = s.recent.iter().map(|w| row(w, mixed)).collect();
    if !s.older.is_empty() {
        node.rows.push(
            NodeRow::new(format!("{} older", s.older.len()))
                .tone(Tone::Accent)
                .action(toggle.clone()),
        );
        node.buttons.push((
            "Hide older".into(),
            StudioAction::HideWorktrees(ids(&s.older)),
        ));
        node.action = Some(toggle.clone());

        let all: Vec<&WorktreeFacts> = s.recent.iter().chain(&s.older).copied().collect();
        let mut open: Vec<NodeRow> = all.iter().map(|w| row(w, mixed)).collect();
        if open.len() > OPEN_MAX_ROWS {
            let more = open.len() - (OPEN_MAX_ROWS - 1);
            open.truncate(OPEN_MAX_ROWS - 1);
            open.push(NodeRow::new(format!("+{more} more")));
        }
        open.push(NodeRow::new("Show fewer").tone(Tone::Accent).action(toggle));
        open.extend(hidden_row.clone());
        node.folded = open;
    } else if let [only] = s.recent.as_slice() {
        node.action = Some(StudioAction::FocusProject(only.project_id.clone()));
    }
    node.rows.extend(hidden_row);
    node
}

/// Every worktrees card for `worktrees`, with `hidden` left out of them.
pub fn cards(worktrees: &[WorktreeFacts], hidden: &[String]) -> Vec<StudioNode> {
    groups(worktrees)
        .iter()
        .map(|(repo, group)| card(repo.as_deref(), group, hidden))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_studio::{DENSE_ROW_HEIGHT, StudioGraph, node_size};

    fn wt(id: &str, repo: &str, at: u64) -> WorktreeFacts {
        WorktreeFacts {
            project_id: id.into(),
            name: format!("{repo} ({id})"),
            repo: Some(repo.into()),
            branch: Some(format!("feat/{id}")),
            last_activity_ms: Some(at),
            ..Default::default()
        }
    }

    fn texts(rows: &[NodeRow]) -> Vec<String> {
        rows.iter().map(|r| r.text.clone()).collect()
    }

    #[test]
    fn age_reads_in_one_word() {
        let h = 3_600_000;
        assert_eq!(age(10_000, 5_000), "now");
        assert_eq!(age(10 * 60_000, 0), "10m");
        assert_eq!(age(5 * h, 0), "5h");
        assert_eq!(age(50 * h, 0), "2d");
        assert_eq!(age(24 * 30 * h, 0), "4w");
        assert_eq!(age(0, 5_000), "now", "a clock behind is not negative");
    }

    #[test]
    fn rows_go_most_recent_first_and_never_active_last() {
        let mut never = wt("c", "acme", 0);
        never.last_activity_ms = None;
        let all = [wt("a", "acme", 10), never, wt("b", "acme", 30)];
        let ids: Vec<&str> = by_recency(&all)
            .iter()
            .map(|w| w.project_id.as_str())
            .collect();
        assert_eq!(ids, ["b", "a", "c"]);
    }

    #[test]
    fn one_repository_is_one_card_and_several_are_one_each() {
        let one = [wt("a", "acme", 1), wt("b", "acme", 2)];
        let g = groups(&one);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].0, None);
        assert_eq!(cards(&one, &[])[0].id, "worktrees");

        let mixed = [wt("a", "web", 1), wt("b", "api", 5), wt("c", "web", 3)];
        let g = groups(&mixed);
        let names: Vec<_> = g.iter().map(|(r, _)| r.clone().unwrap()).collect();
        assert_eq!(names, ["api", "web"], "by their most recent worktree");
        let c = cards(&mixed, &[]);
        assert_eq!(c[1].id, "worktrees:web");
        assert_eq!(texts(&c[1].rows), ["feat/c", "feat/a"]);
    }

    #[test]
    fn a_few_show_and_the_rest_fold_behind_older() {
        let all: Vec<WorktreeFacts> = (0..7).map(|i| wt(&format!("w{i}"), "acme", i)).collect();
        let node = &cards(&all, &[])[0];
        assert_eq!(node.title, "Worktrees (7)");
        assert_eq!(
            texts(&node.rows),
            ["feat/w6", "feat/w5", "feat/w4", "feat/w3", "3 older"]
        );
        assert_eq!(node.action, Some(StudioAction::Toggle("worktrees".into())));
        assert_eq!(
            node.buttons,
            vec![(
                "Hide older".to_string(),
                StudioAction::HideWorktrees(vec!["w2".into(), "w1".into(), "w0".into()])
            )]
        );

        let g = StudioGraph {
            nodes: vec![node.clone()],
            edges: Vec::new(),
        }
        .opened(&["worktrees".into()]);
        let open = &g.nodes[0];
        assert_eq!(open.rows.len(), 8, "all seven and Show fewer");
        assert_eq!(open.rows.last().unwrap().text, "Show fewer");
        assert!(node_size(open).1 > node_size(node).1);
    }

    #[test]
    fn hidden_worktrees_are_counted_and_can_come_back() {
        let all: Vec<WorktreeFacts> = (0..3).map(|i| wt(&format!("w{i}"), "acme", i)).collect();
        let hidden = vec!["w2".to_string(), "w0".to_string()];
        let node = &cards(&all, &hidden)[0];
        assert_eq!(node.title, "Worktrees (1)");
        assert_eq!(node.subtitle.as_deref(), Some("2 hidden"));
        assert_eq!(texts(&node.rows), ["feat/w1", "2 hidden · show"]);
        assert_eq!(
            node.rows[1].action,
            Some(StudioAction::ShowWorktrees(vec!["w2".into(), "w0".into()]))
        );
        assert!(node.buttons.is_empty(), "nothing older to hide");
        assert_eq!(
            node.action,
            Some(StudioAction::FocusProject("w1".into())),
            "one worktree left: the card focuses it"
        );
    }

    #[test]
    fn a_row_carries_what_is_cheaply_known_and_its_actions() {
        let mut w = wt("w1", "acme", 0);
        w.dirty = true;
        w.unpushed = Some(2);
        w.pr = Some((42, PrState::Merged));
        w.age = Some("3h".into());
        let r = row(&w, true);
        assert_eq!(r.text, "feat/w1");
        assert_eq!(r.detail.as_deref(), Some("acme · #42 merged · ● · ↑2 · 3h"));
        assert_eq!(r.tone, Tone::Good);
        assert_eq!(r.action, Some(StudioAction::FocusProject("w1".into())));
        assert_eq!(
            r.buttons,
            vec![
                ("Diff".to_string(), StudioAction::OpenDiff("w1".into())),
                (
                    "Hide".to_string(),
                    StudioAction::HideWorktrees(vec!["w1".into()])
                ),
            ]
        );
        assert!(row(&wt("w2", "acme", 0), false).detail.is_none());
    }

    #[test]
    fn the_agent_studio_draws_one_card_per_repository_without_overlap() {
        use crate::agent_studio::{AGENT, ProjectFacts, StudioInput, assemble, layout, node_rect};
        let input = StudioInput {
            project: Some(ProjectFacts {
                project_id: "p".into(),
                name: "web".into(),
                path: "/src/web".into(),
            }),
            worktrees: (0..10)
                .map(|i| wt(&format!("w{i}"), if i < 6 { "web" } else { "api" }, i))
                .collect(),
            ..Default::default()
        };
        let g = assemble(&input).opened(&["worktrees:web".into()]);
        let cards: Vec<&StudioNode> = g
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Worktree)
            .collect();
        assert_eq!(cards.len(), 2);
        for c in &cards {
            assert!(g.edges.iter().any(|e| e.from == "project" && e.to == c.id));
        }
        let at = layout(&g);
        let rects: Vec<_> = g.nodes.iter().map(|n| node_rect(n, at[&n.id])).collect();
        for (i, a) in rects.iter().enumerate() {
            for b in &rects[i + 1..] {
                let apart =
                    a.right() <= b.x || b.right() <= a.x || a.bottom() <= b.y || b.bottom() <= a.y;
                assert!(apart, "cards overlap");
            }
        }
        assert!(at.contains_key(AGENT));
    }

    #[test]
    fn an_open_card_caps_its_height() {
        let all: Vec<WorktreeFacts> = (0..40).map(|i| wt(&format!("w{i}"), "acme", i)).collect();
        let node = &cards(&all, &[])[0];
        let g = StudioGraph {
            nodes: vec![node.clone()],
            edges: Vec::new(),
        }
        .opened(&["worktrees".into()]);
        let open = &g.nodes[0];
        assert_eq!(open.rows.len(), OPEN_MAX_ROWS + 1);
        assert_eq!(open.rows[OPEN_MAX_ROWS - 1].text, "+25 more");
        let rows_h =
            node_size(open).1 - node_size(&StudioNode::new("x", NodeKind::Worktree, "x")).1;
        assert!(rows_h <= (OPEN_MAX_ROWS + 1) as f32 * DENSE_ROW_HEIGHT + 36.0 + 0.5);
    }
}
