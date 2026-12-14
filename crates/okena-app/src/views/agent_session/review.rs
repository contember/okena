//! Getting the session's PR reviewed, from its `review required` chip.
//!
//! Opening the chip asks the session's daemon who could review the PR
//! (`pr_review_candidates`); a click on a person, or on "Next in rotation",
//! sends `pr_request_review`. The daemon asks them on GitHub, loops the
//! session to `merged` following that reviewer, and tells the agent. See
//! `docs/reference/automations.md#loops`.

use super::{AgentSessionInfo, AgentSessionPanel, OLDER_DAEMON, is_older_daemon};
use crate::views::components::asset_row::{ReviewAsks, ReviewHost, ReviewPicker};
use gpui::*;
use okena_core::agent_loop::ReviewCandidates;
use okena_core::api::ActionRequest;
use okena_core::session_assets::SessionAsset;
use std::rc::Rc;

/// The picker's state, for the one PR it was last opened on.
#[derive(Default)]
pub(super) struct ReviewUi {
    /// The PR the picker below is about.
    pr_url: Option<String>,
    picker: Option<ReviewPicker>,
    /// A request on its way, so a double click does not ask twice.
    requesting: bool,
}

/// What a finished request says, in a toast.
pub(super) fn request_done(answer: &serde_json::Value, number: u32) -> String {
    let reviewer = answer
        .get("reviewer")
        .and_then(|v| v.as_str())
        .unwrap_or("the reviewer");
    let flag = |key: &str| answer.get(key).and_then(|v| v.as_bool()).unwrap_or(false);
    let mut text = if flag("requested") {
        format!("Asked @{reviewer} to review PR #{number}")
    } else {
        format!("@{reviewer} is already asked to review PR #{number}")
    };
    if flag("ready") {
        text.push_str(", marked it ready for review");
    }
    text.push_str("; the loop carries it to merge");
    if !flag("told_agent") {
        text.push_str(". The agent is not running, so it was not told");
    }
    text
}

impl AgentSessionPanel {
    /// What the `review required` chip of `asset` offers: nothing on a closed
    /// session or a row with no PR, else the picker.
    pub(super) fn review_asks(
        &self,
        info: &AgentSessionInfo,
        asset: &SessionAsset,
        cx: &Context<Self>,
    ) -> ReviewAsks {
        let Some(url) = asset
            .pr
            .as_ref()
            .map(|p| p.url.clone())
            .filter(|u| !u.is_empty())
        else {
            return ReviewAsks::None;
        };
        if info.closed() {
            return ReviewAsks::None;
        }
        let requested = info
            .looped
            .as_ref()
            .filter(|l| !l.phase.is_finished())
            .filter(|l| l.pr_url.as_ref().is_none_or(|u| *u == url))
            .and_then(|l| l.reviewer.clone());
        let picker = match (&self.review.pr_url, &self.review.picker) {
            (Some(at), Some(picker)) if *at == url => picker.clone(),
            _ => ReviewPicker::Loading,
        };
        let panel = cx.entity().downgrade();
        let open_url = url.clone();
        let on_open = Rc::new(move |_: &mut Window, cx: &mut App| {
            let url = open_url.clone();
            let _ = panel.update(cx, |this, cx| this.load_reviewers(url, cx));
        });
        let panel = cx.entity().downgrade();
        let number = asset.pr.as_ref().map_or(0, |p| p.number);
        let request = Rc::new(move |reviewer: Option<String>, cx: &mut App| {
            let url = url.clone();
            let _ = panel.update(cx, |this, cx| {
                this.request_review(url, number, reviewer, cx)
            });
        });
        ReviewAsks::Offered(Box::new(ReviewHost {
            picker,
            on_open,
            request,
            requested,
            busy: self.review.requesting,
        }))
    }

    /// Read who could review the PR at `url`, for the picker.
    fn load_reviewers(&mut self, url: String, cx: &mut Context<Self>) {
        if self.review.pr_url.as_deref() != Some(url.as_str()) {
            self.review.pr_url = Some(url.clone());
            self.review.picker = Some(ReviewPicker::Loading);
        } else if !matches!(self.review.picker, Some(ReviewPicker::Ready(_))) {
            self.review.picker = Some(ReviewPicker::Loading);
        }
        cx.notify();
        let client = self.client.clone();
        let daemon_id =
            okena_transport::client::strip_prefix(&self.project_id, client.connection_id());
        let asked = url.clone();
        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || {
                client.post_action(ActionRequest::PrReviewCandidates {
                    project_id: daemon_id,
                    pr_url: asked,
                })
            })
            .await;
            let picker = match result {
                Ok(Some(value)) => match serde_json::from_value::<ReviewCandidates>(value) {
                    Ok(c) => ReviewPicker::Ready(c),
                    Err(e) => ReviewPicker::Failed(format!("Could not read the answer: {e}")),
                },
                Ok(None) => ReviewPicker::Failed("The daemon answered nothing.".into()),
                Err(e) if is_older_daemon(&e) => ReviewPicker::Failed(OLDER_DAEMON.into()),
                Err(e) => ReviewPicker::Failed(format!("Could not find reviewers: {e}")),
            };
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    // A picker opened on another PR since is left alone.
                    if this.review.pr_url.as_deref() == Some(url.as_str()) {
                        this.review.picker = Some(picker);
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    /// Ask `reviewer` (`None`: the default) to review the PR at `url`, and
    /// loop the session to merged.
    fn request_review(
        &mut self,
        url: String,
        number: u32,
        reviewer: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.review.requesting {
            return;
        }
        self.review.requesting = true;
        cx.notify();
        let client = self.client.clone();
        let daemon_id =
            okena_transport::client::strip_prefix(&self.project_id, client.connection_id());
        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || {
                client.post_action(ActionRequest::PrRequestReview {
                    project_id: daemon_id,
                    pr_url: url,
                    reviewer,
                })
            })
            .await;
            cx.update(|cx| {
                match result {
                    Ok(answer) => crate::views::panels::toast::ToastManager::success(
                        request_done(&answer.unwrap_or_default(), number),
                        cx,
                    ),
                    Err(e) if is_older_daemon(&e) => {
                        crate::views::panels::toast::ToastManager::error(OLDER_DAEMON, cx)
                    }
                    Err(e) => crate::views::panels::toast::ToastManager::error(
                        format!("Could not get PR #{number} reviewed: {e}"),
                        cx,
                    ),
                }
                let _ = this.update(cx, |this, cx| {
                    this.review.requesting = false;
                    // The requested list changed: read it afresh next time.
                    this.review.picker = None;
                    cx.notify();
                });
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::request_done;

    #[test]
    fn the_toast_says_who_was_asked_and_what_else_happened() {
        let answer = serde_json::json!({
            "reviewer": "alice", "requested": true, "ready": true, "told_agent": true
        });
        assert_eq!(
            request_done(&answer, 42),
            "Asked @alice to review PR #42, marked it ready for review; the loop carries it to merge"
        );
        let answer = serde_json::json!({
            "reviewer": "bob", "requested": false, "ready": false, "told_agent": false
        });
        assert_eq!(
            request_done(&answer, 7),
            "@bob is already asked to review PR #7; the loop carries it to merge. The agent is not running, so it was not told"
        );
    }
}
