//! Prompts waiting for the pane's MCP channel server (`okena claude-remote
//! channel`), which long-polls for them.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use tokio::sync::oneshot;

/// The channel still counts as attached this long after a poll returned, so a
/// prompt sent while the server is between two polls goes to the channel.
const ATTACH_GRACE: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(super) struct ChannelState {
    prompts: VecDeque<String>,
    /// The outstanding poll, if any. A newer poll finishes an older one.
    waiter: Option<ChannelWaiter>,
    last_poll_end: Option<Instant>,
    delivery: Delivery,
    /// The prompt pushed to learn [`Delivery`], until `claude` submits it or
    /// the hub gives up on it.
    check: Option<DeliveryCheck>,
}

/// Whether the `claude` behind the channel acts on what it is handed. One
/// without a claude.ai login, or without the development-channels flag, takes
/// the prompts and drops them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Delivery {
    #[default]
    Unverified,
    Confirmed,
    Ignored,
}

struct DeliveryCheck {
    generation: u64,
    /// The session the prompt was sent to; `None` before any was known.
    session: Option<String>,
    confirmed: oneshot::Sender<()>,
}

struct ChannelWaiter {
    poll_id: u64,
    respond: oneshot::Sender<Vec<String>>,
}

pub(super) enum PollStart {
    Ready(Vec<String>),
    Wait(oneshot::Receiver<Vec<String>>),
}

impl ChannelState {
    pub fn is_attached(&self, now: Instant) -> bool {
        self.waiter.is_some()
            || self
                .last_poll_end
                .is_some_and(|end| now.saturating_duration_since(end) <= ATTACH_GRACE)
    }

    /// Queue `prompt` and hand everything queued to the outstanding poll.
    pub fn push(&mut self, prompt: String, now: Instant) {
        self.prompts.push_back(prompt);
        let Some(waiter) = self.waiter.take() else {
            return;
        };
        let prompts: Vec<String> = self.prompts.drain(..).collect();
        match waiter.respond.send(prompts) {
            Ok(()) => self.last_poll_end = Some(now),
            // The poll went away in the meantime; keep the prompts for the next.
            Err(prompts) => self.prompts = prompts.into(),
        }
    }

    pub fn begin_poll(&mut self, poll_id: u64, now: Instant) -> PollStart {
        if let Some(older) = self.waiter.take() {
            let _ = older.respond.send(Vec::new());
        }
        if !self.prompts.is_empty() {
            self.last_poll_end = Some(now);
            return PollStart::Ready(self.prompts.drain(..).collect());
        }
        let (respond, receive) = oneshot::channel();
        self.waiter = Some(ChannelWaiter { poll_id, respond });
        PollStart::Wait(receive)
    }

    /// The poll `poll_id` returned or was dropped. A poll that is no longer
    /// the outstanding one was already answered and timed.
    pub fn end_poll(&mut self, poll_id: u64, now: Instant) {
        if self
            .waiter
            .as_ref()
            .is_some_and(|waiter| waiter.poll_id == poll_id)
        {
            self.waiter = None;
            self.last_poll_end = Some(now);
        }
    }

    /// The session ended: its channel server exits with it.
    pub fn detach(&mut self) {
        if let Some(waiter) = self.waiter.take() {
            let _ = waiter.respond.send(Vec::new());
        }
        self.last_poll_end = None;
    }

    pub fn clear_prompts(&mut self) {
        self.prompts.clear();
    }

    pub fn delivery(&self) -> Delivery {
        self.delivery
    }

    /// A check is waiting for `claude` to submit its prompt.
    pub fn checking(&self) -> bool {
        self.check.is_some()
    }

    /// [`push`](Self::push) `prompt`, sent to `session`, to learn whether
    /// `claude` acts on the channel. The receiver gets `()` when
    /// [`confirm`](Self::confirm) runs, and closes when
    /// [`cancel_check`](Self::cancel_check) does.
    pub fn push_checked(
        &mut self,
        prompt: String,
        generation: u64,
        session: Option<String>,
        now: Instant,
    ) -> oneshot::Receiver<()> {
        let (confirmed, receive) = oneshot::channel();
        self.check = Some(DeliveryCheck {
            generation,
            session,
            confirmed,
        });
        self.push(prompt, now);
        receive
    }

    /// `claude` submitted a prompt it got through the channel.
    pub fn confirm(&mut self) {
        self.delivery = Delivery::Confirmed;
        if let Some(check) = self.check.take() {
            let _ = check.confirmed.send(());
        }
    }

    /// The check `generation` ran out: the channel is ignored, and `prompt`
    /// is taken back if no poll took it yet. False when the check is no
    /// longer this one's, as [`confirm`](Self::confirm) ended it.
    pub fn give_up(&mut self, generation: u64, prompt: &str) -> bool {
        if !self
            .check
            .as_ref()
            .is_some_and(|check| check.generation == generation)
        {
            return false;
        }
        self.check = None;
        self.delivery = Delivery::Ignored;
        if let Some(index) = self.prompts.iter().position(|queued| queued == prompt) {
            self.prompts.remove(index);
        }
        true
    }

    /// Another `claude` may run behind the channel now.
    pub fn forget_delivery(&mut self) {
        self.delivery = Delivery::Unverified;
    }

    /// The session the check's prompt was for ended, or `starting` took the
    /// pane: its prompt is not delivered to another one. A check sent before
    /// any session was known is the starting session's own.
    pub fn cancel_check(&mut self, starting: Option<&str>) {
        let keep = self.check.as_ref().is_some_and(|check| {
            starting.is_some() && (check.session.is_none() || check.session.as_deref() == starting)
        });
        if !keep {
            self.check = None;
        }
    }

    pub fn queued(&self) -> usize {
        self.prompts.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attached_while_polling_and_for_the_grace_period_after() {
        let start = Instant::now();
        let mut channel = ChannelState::default();
        assert!(!channel.is_attached(start));

        let PollStart::Wait(_receive) = channel.begin_poll(1, start) else {
            panic!("nothing queued, the poll must wait");
        };
        assert!(channel.is_attached(start + Duration::from_secs(60)));

        channel.end_poll(1, start);
        assert!(channel.is_attached(start + Duration::from_secs(10)));
        assert!(!channel.is_attached(start + Duration::from_secs(11)));
    }

    #[test]
    fn detach_ignores_the_late_end_of_the_ended_poll() {
        let now = Instant::now();
        let mut channel = ChannelState::default();
        let PollStart::Wait(_receive) = channel.begin_poll(1, now) else {
            panic!("nothing queued, the poll must wait");
        };

        channel.detach();
        channel.end_poll(1, now);

        assert!(!channel.is_attached(now));
    }

    #[test]
    fn push_wakes_the_waiting_poll() {
        let now = Instant::now();
        let mut channel = ChannelState::default();
        let PollStart::Wait(mut receive) = channel.begin_poll(1, now) else {
            panic!("nothing queued, the poll must wait");
        };

        channel.push("hello".into(), now);

        assert_eq!(
            receive.try_recv().expect("woken"),
            vec!["hello".to_string()]
        );
        assert_eq!(channel.queued(), 0);
        assert!(channel.is_attached(now));
    }

    #[test]
    fn prompts_queued_between_polls_are_returned_at_once() {
        let now = Instant::now();
        let mut channel = ChannelState::default();
        channel.push("a".into(), now);
        channel.push("b".into(), now);

        let PollStart::Ready(prompts) = channel.begin_poll(1, now) else {
            panic!("queued prompts must be returned immediately");
        };
        assert_eq!(prompts, vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn newer_poll_finishes_the_older_one_empty() {
        let now = Instant::now();
        let mut channel = ChannelState::default();
        let PollStart::Wait(mut older) = channel.begin_poll(1, now) else {
            panic!("must wait");
        };
        let PollStart::Wait(mut newer) = channel.begin_poll(2, now) else {
            panic!("must wait");
        };
        assert_eq!(older.try_recv().expect("finished"), Vec::<String>::new());

        // The older poll ending must not detach the newer one.
        channel.end_poll(1, now);
        channel.push("x".into(), now);
        assert_eq!(newer.try_recv().expect("woken"), vec!["x".to_string()]);
    }

    #[test]
    fn a_confirmed_check_marks_the_channel_working() {
        let now = Instant::now();
        let mut channel = ChannelState::default();
        let mut confirmed = channel.push_checked("hello".into(), 1, None, now);
        assert!(channel.checking());
        assert_eq!(channel.delivery(), Delivery::Unverified);

        channel.confirm();

        assert_eq!(confirmed.try_recv(), Ok(()));
        assert!(!channel.checking());
        assert_eq!(channel.delivery(), Delivery::Confirmed);
        // Confirmed already: giving up no longer applies.
        assert!(!channel.give_up(1, "hello"));
        assert_eq!(channel.delivery(), Delivery::Confirmed);
    }

    #[test]
    fn giving_up_takes_back_an_unpolled_prompt() {
        let now = Instant::now();
        let mut channel = ChannelState::default();
        channel.push("earlier".into(), now);
        let _confirmed = channel.push_checked("hello".into(), 7, None, now);

        assert!(!channel.give_up(6, "hello"));
        assert!(channel.give_up(7, "hello"));

        assert_eq!(channel.delivery(), Delivery::Ignored);
        assert!(!channel.checking());
        let PollStart::Ready(prompts) = channel.begin_poll(1, now) else {
            panic!("the earlier prompt is still queued");
        };
        assert_eq!(prompts, vec!["earlier".to_string()]);

        channel.forget_delivery();
        assert_eq!(channel.delivery(), Delivery::Unverified);
    }

    #[test]
    fn a_check_ends_with_its_session() {
        let now = Instant::now();
        let mut channel = ChannelState::default();

        // Sent before any session was known: the first one to start owns
        // it, and it ends with its end.
        let mut early = channel.push_checked("a".into(), 1, None, now);
        channel.cancel_check(Some("s1"));
        assert!(channel.checking());
        channel.cancel_check(None);
        assert!(!channel.checking());
        assert!(matches!(
            early.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));

        // Sent to s1: it survives s1 starting again, not another session.
        let mut checked = channel.push_checked("b".into(), 2, Some("s1".into()), now);
        channel.cancel_check(Some("s1"));
        assert!(channel.checking());
        channel.cancel_check(Some("s2"));
        assert!(!channel.checking());
        assert!(matches!(
            checked.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
    }

    #[test]
    fn push_to_a_dropped_poll_keeps_the_prompt() {
        let now = Instant::now();
        let mut channel = ChannelState::default();
        let PollStart::Wait(receive) = channel.begin_poll(1, now) else {
            panic!("must wait");
        };
        drop(receive);

        channel.push("kept".into(), now);
        assert_eq!(channel.queued(), 1);
    }
}
