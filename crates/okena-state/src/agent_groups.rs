//! Agents grouped as one piece of work.
//!
//! A group is an agent session together with everything listed under it:
//! the sessions [`crate::agent_tree`] puts below it (started beside it, on
//! its task's sub-tasks, on the same task or the same OpenSpec change), and
//! the *pane agents* of each — an agent someone opened in another pane of a
//! session's window, which has its own terminal and state but no session of
//! its own.
//!
//! Pure, like `active_agents`: the sidebar gathers what it mirrors from the
//! daemon and draws these answers; the daemon uses [`split_panes`] to keep a
//! session's report on its own agent's pane.

use crate::active_agents::{ActiveAgent, AgentTier};

/// Which panes of a session run which agent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaneSplit {
    /// The session's own agent: its agent pane while that runs, or — for a
    /// session with no agent pane — the first pane running an agent.
    pub lead: Option<String>,
    /// Every other pane running an agent, in layout order: the pane agents.
    pub others: Vec<String>,
}

/// Split a session's panes into its own agent and its pane agents.
///
/// `has_agent_pane` says the layout marks a pane as the session's agent;
/// `agent_pane` is that pane's terminal while it runs. A session with an agent
/// pane never takes another pane as its lead, even while its own agent is
/// stopped: a `claude` opened beside a stopped agent is a guest in the
/// window, not the session's agent. `terminals` is the layout's terminals in
/// order; `runs_agent` says which of them run an agent.
pub fn split_panes(
    has_agent_pane: bool,
    agent_pane: Option<&str>,
    terminals: &[String],
    runs_agent: impl Fn(&str) -> bool,
) -> PaneSplit {
    let mut split = PaneSplit::default();
    if has_agent_pane {
        split.lead = agent_pane.map(str::to_string);
    }
    for terminal in terminals {
        if Some(terminal.as_str()) == split.lead.as_deref() || !runs_agent(terminal) {
            continue;
        }
        if !has_agent_pane && split.lead.is_none() {
            split.lead = Some(terminal.clone());
        } else {
            split.others.push(terminal.clone());
        }
    }
    split
}

/// The session at the top of `id`'s group by who started whom: follow
/// `started_by` (as `starter_of` reads it, for live sessions only) up as far
/// as it goes. `id` itself when nothing started it. A loop in the records
/// stops at the first session seen twice.
pub fn umbrella_of(id: &str, starter_of: impl Fn(&str) -> Option<String>) -> String {
    let mut seen = vec![id.to_string()];
    let mut at = id.to_string();
    while let Some(next) = starter_of(&at) {
        if seen.contains(&next) || seen.len() > 32 {
            break;
        }
        seen.push(next.clone());
        at = next;
    }
    at
}

/// What the action that starts another agent in a session's group is called
/// there: after the work the session is on, which the new agent shares.
pub fn start_label(on_spec: bool, on_task: bool) -> &'static str {
    match (on_spec, on_task) {
        (true, _) => "New agent on this spec",
        (false, true) => "New agent on this task",
        (false, false) => "New agent beside it",
    }
}

/// A group in list order: its top session and the rest, depth-first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub root: String,
    /// Everything listed under the root, in list order, with its depth
    /// (1 for the root's own members).
    pub members: Vec<(String, usize)>,
}

/// Cut a depth-ordered list (`agent_tree` / `agent_order` order: every
/// session followed by what sits under it, one deeper) into groups.
pub fn groups_of(rows: &[(String, usize)]) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for (id, depth) in rows {
        match groups.last_mut() {
            Some(group) if *depth > 0 => group.members.push((id.clone(), *depth)),
            _ => groups.push(Group {
                root: id.clone(),
                members: Vec::new(),
            }),
        }
    }
    groups
}

/// The member that sets how a group is drawn and where it goes: the one that
/// asks most of you, the most recently active among those, the first listed
/// on a tie. `None` for no members.
pub fn lead_of(members: &[ActiveAgent]) -> Option<&ActiveAgent> {
    members.iter().enumerate().min_by(|(ia, a), (ib, b)| {
        AgentTier::of(a.activity)
            .cmp(&AgentTier::of(b.activity))
            .then_with(|| b.last_activity_at.cmp(&a.last_activity_at))
            .then_with(|| ia.cmp(ib))
    })
    .map(|(_, member)| member)
}

/// A group as one entry of the Active view: under its root's id, doing what
/// its [`lead_of`] does, last active when any member last was.
///
/// So a group lands in "Needs you" when any agent in it needs you, and is
/// never left out as quiet while one of them works. `members` includes the
/// root.
pub fn as_entry(root: &str, members: &[ActiveAgent]) -> Option<ActiveAgent> {
    let lead = lead_of(members)?;
    Some(ActiveAgent {
        id: root.to_string(),
        activity: lead.activity,
        last_activity_at: members.iter().filter_map(|m| m.last_activity_at).max(),
    })
}

/// Which members a group shows: all of them when it is open; when folded,
/// only those that need you or are working, so folding never hides an agent
/// you have to look at. Returns one flag per tier given, and how many are
/// hidden.
pub fn shown_members(tiers: &[AgentTier], folded: bool) -> (Vec<bool>, usize) {
    let shown: Vec<bool> = tiers
        .iter()
        .map(|tier| !folded || *tier != AgentTier::Idle)
        .collect();
    let hidden = shown.iter().filter(|s| !**s).count();
    (shown, hidden)
}

/// What a group's fold row says: how many agents are in it beside the top
/// one, how many need you, and — folded — how many quiet ones it hides.
pub fn fold_summary(tiers: &[AgentTier], hidden: usize) -> String {
    let needs = tiers.iter().filter(|t| **t == AgentTier::NeedsYou).count();
    let noun = if tiers.len() == 1 { "agent" } else { "agents" };
    let mut text = format!("{} more {noun}", tiers.len());
    if needs > 0 {
        text.push_str(&format!(" · {needs} need you"));
    }
    if hidden > 0 {
        text.push_str(&format!(" · {hidden} quiet hidden"));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use okena_core::agent_activity::AgentActivity;

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_agent_pane_leads_and_other_agents_are_pane_agents() {
        let split = split_panes(true, Some("a"), &ids(&["x", "a", "b", "c"]), |t| t != "c");
        assert_eq!(split.lead.as_deref(), Some("a"));
        assert_eq!(split.others, ids(&["x", "b"]));
    }

    #[test]
    fn a_stopped_agent_pane_does_not_hand_its_place_to_a_guest() {
        let split = split_panes(true, None, &ids(&["x"]), |_| true);
        assert_eq!(split.lead, None);
        assert_eq!(split.others, ids(&["x"]));
    }

    #[test]
    fn without_an_agent_pane_the_first_agent_leads() {
        let split = split_panes(false, None, &ids(&["shell", "a", "b"]), |t| t != "shell");
        assert_eq!(split.lead.as_deref(), Some("a"));
        assert_eq!(split.others, ids(&["b"]));
    }

    #[test]
    fn plain_shells_are_nobodys_agents() {
        let split = split_panes(true, Some("a"), &ids(&["a", "s"]), |t| t == "a");
        assert!(split.others.is_empty());
    }

    #[test]
    fn the_umbrella_is_the_top_of_the_started_by_chain() {
        let starter = |id: &str| match id {
            "c" => Some("b".to_string()),
            "b" => Some("a".to_string()),
            _ => None,
        };
        assert_eq!(umbrella_of("c", starter), "a");
        assert_eq!(umbrella_of("a", starter), "a");
        let looped = |id: &str| match id {
            "x" => Some("y".to_string()),
            _ => Some("x".to_string()),
        };
        // Terminates; which of the two it stops at does not matter.
        assert!(["x", "y"].contains(&umbrella_of("x", looped).as_str()));
    }

    #[test]
    fn the_start_action_names_the_shared_work() {
        assert_eq!(start_label(true, true), "New agent on this spec");
        assert_eq!(start_label(false, true), "New agent on this task");
        assert_eq!(start_label(false, false), "New agent beside it");
    }

    #[test]
    fn a_depth_list_cuts_into_groups() {
        let rows = vec![
            ("a".to_string(), 0),
            ("a1".to_string(), 1),
            ("a11".to_string(), 2),
            ("b".to_string(), 0),
        ];
        let groups = groups_of(&rows);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].root, "a");
        assert_eq!(
            groups[0].members,
            vec![("a1".to_string(), 1), ("a11".to_string(), 2)]
        );
        assert!(groups[1].members.is_empty());
    }

    fn agent(id: &str, activity: AgentActivity, at: Option<u64>) -> ActiveAgent {
        ActiveAgent {
            id: id.into(),
            activity,
            last_activity_at: at,
        }
    }

    #[test]
    fn the_member_that_needs_you_leads_the_group() {
        let members = [
            agent("root", AgentActivity::Done, Some(50)),
            agent("busy", AgentActivity::Working, Some(40)),
            agent("asks", AgentActivity::NeedsInput, Some(10)),
        ];
        assert_eq!(lead_of(&members).map(|m| m.id.as_str()), Some("asks"));
        let entry = as_entry("root", &members).expect("an entry");
        assert_eq!(entry.id, "root");
        assert_eq!(entry.activity, AgentActivity::NeedsInput);
        assert_eq!(entry.last_activity_at, Some(50));
    }

    #[test]
    fn on_a_tie_the_most_recent_then_the_first_leads() {
        let members = [
            agent("a", AgentActivity::Working, Some(10)),
            agent("b", AgentActivity::Working, Some(20)),
            agent("c", AgentActivity::Working, Some(20)),
        ];
        assert_eq!(lead_of(&members).map(|m| m.id.as_str()), Some("b"));
        assert_eq!(lead_of(&[]), None);
    }

    #[test]
    fn a_working_member_keeps_a_quiet_group_in_the_active_view() {
        // The root has been idle for a week; a member works. The entry is
        // working, so the cutoff for quiet agents does not drop it.
        let members = [
            agent("root", AgentActivity::Done, Some(1)),
            agent("m", AgentActivity::Working, None),
        ];
        let entry = as_entry("root", &members).expect("an entry");
        assert_eq!(AgentTier::of(entry.activity), AgentTier::Working);
    }

    #[test]
    fn folding_hides_only_quiet_members() {
        let tiers = [AgentTier::Idle, AgentTier::NeedsYou, AgentTier::Working, AgentTier::Idle];
        assert_eq!(shown_members(&tiers, false), (vec![true; 4], 0));
        assert_eq!(
            shown_members(&tiers, true),
            (vec![false, true, true, false], 2)
        );
    }

    #[test]
    fn the_fold_row_says_what_is_in_the_group() {
        let tiers = [AgentTier::Idle, AgentTier::NeedsYou, AgentTier::Working];
        assert_eq!(fold_summary(&tiers, 0), "3 more agents · 1 need you");
        assert_eq!(fold_summary(&tiers, 1), "3 more agents · 1 need you · 1 quiet hidden");
        assert_eq!(fold_summary(&[AgentTier::Idle], 1), "1 more agent · 1 quiet hidden");
    }
}
