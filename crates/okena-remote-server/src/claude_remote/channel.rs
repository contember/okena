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
    prompt: String,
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

    /// Drop the queued prompts, except a running check's own.
    pub fn clear_prompts(&mut self) {
        let checked = self.check.as_ref().map(|check| check.prompt.as_str());
        self.prompts
            .retain(|prompt| Some(prompt.as_str()) == checked);
    }

    pub fn delivery(&self) -> Delivery {
        self.delivery
    }

    /// A check is waiting for `claude` to submit its prompt.
    pub fn checking(&self) -> bool {
        self.check.is_some()
    }

    /// [`push`](Self::push) `prompt`, sent to `session`, to learn whether
    /// `claude` acts on the channel. The receiver gets `()` when `claude`
    /// submits that prompt ([`submitted`](Self::submitted)), and closes when
    /// [`cancel_check`](Self::cancel_check) ends the check.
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
            prompt: prompt.clone(),
            session,
            confirmed,
        });
        self.push(prompt, now);
        receive
    }

    /// `claude` submitted `text`, which it got through the channel, in
    /// `session`. Ends the check of that prompt sent to that session, or to
    /// none known yet (a resumed session submits before its `SessionStart`).
    pub fn submitted(&mut self, text: &str, session: Option<&str>) {
        if self.check.as_ref().is_some_and(|check| {
            is_submit_of(text, &check.prompt)
                && (check.session.is_none() || check.session.as_deref() == session)
        }) && let Some(check) = self.check.take()
        {
            self.delivery = Delivery::Confirmed;
            let _ = check.confirmed.send(());
        }
    }

    /// The pane's own `claude` submitted a channel prompt: the channel works.
    pub fn mark_working(&mut self) {
        self.delivery = Delivery::Confirmed;
    }

    /// The check `generation` ran out: the channel is ignored, and its prompt
    /// is taken back if no poll took it yet. Returns the session the prompt
    /// was for; `None` when the check is no longer this one's.
    pub fn give_up(&mut self, generation: u64) -> Option<Option<String>> {
        if !self
            .check
            .as_ref()
            .is_some_and(|check| check.generation == generation)
        {
            return None;
        }
        let check = self.check.take()?;
        let queued = self
            .prompts
            .iter()
            .position(|queued| *queued == check.prompt);
        // A channel submit during the check, of text that did not match:
        // claude took the polled prompt in some other form.
        if self.delivery == Delivery::Confirmed && queued.is_none() {
            let _ = check.confirmed.send(());
            return None;
        }
        self.delivery = Delivery::Ignored;
        if let Some(index) = queued {
            self.prompts.remove(index);
        }
        Some(check.session)
    }

    /// Another `claude` may run behind the channel now.
    pub fn forget_delivery(&mut self) {
        self.delivery = Delivery::Unverified;
    }

    /// The pane's `claude` reported `session`: a check sent before any session
    /// was known is that session's.
    pub fn bind_check(&mut self, session: &str) {
        if let Some(check) = self.check.as_mut()
            && check.session.is_none()
        {
            check.session = Some(session.to_string());
        }
    }

    /// The session the check's prompt was for ended, or `starting` took the
    /// pane: its prompt is not delivered to another one. A check sent before
    /// any session was known belongs to the first one to start.
    pub fn cancel_check(&mut self, starting: Option<&str>) {
        let Some(check) = self.check.as_mut() else {
            return;
        };
        match (starting, check.session.as_deref()) {
            (Some(started), None) => check.session = Some(started.to_string()),
            (Some(started), Some(session)) if started == session => {}
            _ => self.check = None,
        }
    }

    pub fn queued(&self) -> usize {
        self.prompts.len()
    }
}

/// Whether `submitted` (the wrapper's content) is `prompt`. Claude may
/// escape the content as XML text, which is not documented either way.
fn is_submit_of(submitted: &str, prompt: &str) -> bool {
    let prompt = prompt.trim();
    submitted == prompt || unescape_xml(submitted) == prompt
}

fn unescape_xml(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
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
    fn only_its_own_prompt_ends_a_check() {
        let now = Instant::now();
        let mut channel = ChannelState::default();
        let mut confirmed = channel.push_checked("hello\n".into(), 1, None, now);
        assert!(channel.checking());

        channel.submitted("another prompt", None);
        assert!(channel.checking());
        assert_eq!(channel.delivery(), Delivery::Unverified);

        // Bound to s2: the same text submitted in s1 is s1's own prompt.
        channel.bind_check("s2");
        channel.bind_check("s3");
        channel.submitted("hello", Some("s1"));
        assert!(channel.checking());

        channel.submitted("hello", Some("s2"));
        assert_eq!(confirmed.try_recv(), Ok(()));
        assert!(!channel.checking());
        assert_eq!(channel.delivery(), Delivery::Confirmed);
        // Confirmed already: giving up no longer applies.
        assert_eq!(channel.give_up(1), None);
        assert_eq!(channel.delivery(), Delivery::Confirmed);
    }

    #[test]
    fn a_submit_matches_its_prompt_escaped_or_not() {
        let prompt = "fix <T> & \"it\"\n";
        assert!(is_submit_of("fix <T> & \"it\"", prompt));
        assert!(is_submit_of("fix &lt;T&gt; &amp; &quot;it&quot;", prompt));
        assert!(!is_submit_of("fix <U>", prompt));
        // Text that reads as an entity matches as typed.
        assert!(is_submit_of("&lt;", "&lt;"));
    }

    #[test]
    fn giving_up_takes_back_an_unpolled_prompt() {
        let now = Instant::now();
        let mut channel = ChannelState::default();
        channel.push("earlier".into(), now);
        let _confirmed = channel.push_checked("hello".into(), 7, Some("s1".into()), now);

        assert_eq!(channel.give_up(6), None);
        assert_eq!(channel.give_up(7), Some(Some("s1".to_string())));

        assert_eq!(channel.delivery(), Delivery::Ignored);
        assert!(!channel.checking());
        let PollStart::Ready(prompts) = channel.begin_poll(1, now) else {
            panic!("the earlier prompt is still queued");
        };
        assert_eq!(prompts, vec!["earlier".to_string()]);

        channel.forget_delivery();
        assert_eq!(channel.delivery(), Delivery::Unverified);
        channel.mark_working();
        assert_eq!(channel.delivery(), Delivery::Confirmed);
    }

    #[test]
    fn a_polled_check_counts_as_taken_once_the_channel_worked_meanwhile() {
        let now = Instant::now();
        let mut channel = ChannelState::default();
        let mut confirmed = channel.push_checked("line1\nline2".into(), 1, None, now);
        let PollStart::Ready(_) = channel.begin_poll(1, now) else {
            panic!("the prompt is queued");
        };
        // Its submit came back as other text.
        channel.submitted("line1\r\nline2", None);
        channel.mark_working();

        assert_eq!(channel.give_up(1), None);
        assert_eq!(confirmed.try_recv(), Ok(()));
        assert_eq!(channel.delivery(), Delivery::Confirmed);
    }

    #[test]
    fn a_check_ends_with_its_session() {
        let now = Instant::now();
        let mut channel = ChannelState::default();

        // Sent before any session was known: the first one to start owns
        // it, from then on like any other.
        let mut early = channel.push_checked("a".into(), 1, None, now);
        channel.cancel_check(Some("s1"));
        assert!(channel.checking());
        channel.cancel_check(Some("s1"));
        assert!(channel.checking());
        channel.cancel_check(Some("s2"));
        assert!(!channel.checking());
        assert!(matches!(
            early.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));

        // The session ended.
        let mut ended = channel.push_checked("b".into(), 2, Some("s2".into()), now);
        channel.cancel_check(None);
        assert!(!channel.checking());
        assert!(matches!(
            ended.try_recv(),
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
