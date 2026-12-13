//! What an agent's sidebar card says about it.
//!
//! Pure, and GPUI-free like `activity_order`. What an agent is doing is decided
//! by the daemon from the agent's own signals — see `okena_core::agent_activity`
//! — so the sidebar, the session panel and the Tasks view cannot disagree. A
//! card adds only what the sidebar knows itself: whether anything is running
//! in the session at all.

pub use okena_core::agent_activity::AgentActivity as CardState;
pub use okena_workspace::state::active_agents::AgentTier;

/// How strongly a card is drawn, by how much its agent asks of you.
///
/// Three tiers, from [`AgentTier::of`] — the classification the Active view
/// sorts by, so a card's look and its place cannot disagree. The tier shows
/// through opacity and how much status colour the card carries, so the list
/// reads at a glance; the state label beside the badge is secondary.
/// Every colour is a theme colour with one of these alphas over the sidebar's
/// own background, so light and dark themes keep the same ranking.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CardEmphasis {
    /// Alpha of the status bar on the card's left edge.
    pub bar_alpha: f32,
    /// Alpha of the status-colour wash over the card; 0 for none.
    pub tint_alpha: f32,
    /// Alpha of a status-coloured edge; `None` keeps the neutral border.
    pub edge_alpha: Option<f32>,
    /// Opacity of the whole card's content. Hover brings it back to 1.
    pub opacity: f32,
    /// Whether the title is drawn bolder.
    pub bold_title: bool,
}

impl CardEmphasis {
    /// The emphasis for an agent in `tier`.
    pub const fn of(tier: AgentTier) -> Self {
        match tier {
            // The strongest status colour, a wash you notice, its own edge.
            AgentTier::NeedsYou => CardEmphasis {
                bar_alpha: 1.0,
                tint_alpha: 0.12,
                edge_alpha: Some(0.55),
                opacity: 1.0,
                bold_title: true,
            },
            // Clear colour on the bar and a light wash; neutral edge.
            AgentTier::Working => CardEmphasis {
                bar_alpha: 0.9,
                tint_alpha: 0.05,
                edge_alpha: None,
                opacity: 1.0,
                bold_title: false,
            },
            // Nothing for you: dimmed, a faint bar, no wash.
            AgentTier::Idle => CardEmphasis {
                bar_alpha: 0.45,
                tint_alpha: 0.0,
                edge_alpha: None,
                opacity: 0.5,
                bold_title: false,
            },
        }
    }

    /// The emphasis for an agent in `state`.
    pub const fn of_state(state: CardState) -> Self {
        Self::of(AgentTier::of(state))
    }
}

/// A card's state: stopped when nothing runs, otherwise what the daemon says.
///
/// A running agent the daemon has not described — one on a daemon from before
/// agent activity — shows as working, which is what it was always shown as.
pub fn card_state(running: bool, activity: Option<CardState>) -> CardState {
    if !running {
        return CardState::Stopped;
    }
    activity.unwrap_or(CardState::Working)
}

/// The colour an agent's card is tinted with, as hue and lightness.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AgentColor {
    pub hue: f32,
    pub lightness: f32,
}

/// An agent's colour. A top-level agent gets its own, keyed by `key`; a
/// sub-agent takes its family's exactly, so an epic's agents read as one piece
/// of work.
pub fn agent_color(key: &str, family: Option<AgentColor>) -> AgentColor {
    family.unwrap_or(AgentColor {
        hue: okena_ui::identity_color::identity_hue(key),
        lightness: 0.55,
    })
}

/// A subtree's summary for its container header: how many sub-agents, and how
/// many of them want you.
pub fn subtree_summary(children: &[CardState]) -> String {
    let waiting = children.iter().filter(|c| c.wants_attention()).count();
    let noun = if children.len() == 1 {
        "sub-agent"
    } else {
        "sub-agents"
    };
    match waiting {
        0 => format!("{} {noun}", children.len()),
        n => format!("{} {noun} · {n} need you", children.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::{CardState, agent_color, card_state, subtree_summary};

    #[test]
    fn a_running_agent_shows_what_the_daemon_says() {
        let s = card_state(true, Some(CardState::ReadyForReview));
        assert_eq!(s, CardState::ReadyForReview);
        assert!(s.wants_attention());
        assert_eq!(
            card_state(true, Some(CardState::NeedsInput)),
            CardState::NeedsInput
        );
    }

    #[test]
    fn waiting_without_a_reason_is_not_attention() {
        let s = card_state(true, Some(CardState::Waiting));
        assert_eq!(s, CardState::Waiting);
        assert!(!s.wants_attention());
    }

    #[test]
    fn nothing_running_is_stopped_whatever_it_last_said() {
        assert_eq!(
            card_state(false, Some(CardState::Blocked)),
            CardState::Stopped
        );
    }

    #[test]
    fn an_agent_the_daemon_has_not_described_is_working() {
        assert_eq!(card_state(true, None), CardState::Working);
    }

    #[test]
    fn needs_you_is_strongest_and_idle_is_dimmed() {
        use super::{AgentTier, CardEmphasis};
        let needs = CardEmphasis::of_state(CardState::NeedsInput);
        let working = CardEmphasis::of_state(CardState::Working);
        let idle = CardEmphasis::of_state(CardState::Stopped);
        assert_eq!(needs, CardEmphasis::of(AgentTier::NeedsYou));
        assert!(needs.bar_alpha > working.bar_alpha && working.bar_alpha > idle.bar_alpha);
        assert!(needs.tint_alpha > working.tint_alpha && working.tint_alpha > idle.tint_alpha);
        assert_eq!(idle.tint_alpha, 0.0);
        assert!(needs.bold_title && !working.bold_title && !idle.bold_title);
        assert!(needs.edge_alpha.is_some() && idle.edge_alpha.is_none());
        assert_eq!(working.opacity, 1.0);
        assert!((0.4..=0.55).contains(&idle.opacity), "idle is visibly dimmed");
    }

    #[test]
    fn a_waiting_agent_is_drawn_idle_like_a_done_one() {
        use super::CardEmphasis;
        assert_eq!(
            CardEmphasis::of_state(CardState::Waiting),
            CardEmphasis::of_state(CardState::Done)
        );
        assert_eq!(
            CardEmphasis::of_state(CardState::Blocked),
            CardEmphasis::of_state(CardState::ReadyForReview)
        );
    }

    #[test]
    fn a_sub_agent_has_its_parents_colour() {
        let parent = agent_color("epic", None);
        assert_eq!(agent_color("story", Some(parent)), parent);
    }

    #[test]
    fn a_subtree_summary_counts_what_needs_you() {
        assert_eq!(
            subtree_summary(&[CardState::Working, CardState::NeedsInput]),
            "2 sub-agents · 1 need you"
        );
        assert_eq!(subtree_summary(&[CardState::Working]), "1 sub-agent");
    }
}
