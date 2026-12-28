//! Confirm path of CloseWorktreeDialog — dispatches the daemon-side
//! `CloseWorktree` action. The stash/fetch/rebase/merge/push/delete-branch
//! pipeline (and all hook integration) now runs on the daemon inside
//! `Workspace::close_worktree`; the dialog only forwards the raw checkbox flags
//! and reflects success/failure.

use super::{CloseWorktreeDialog, ProcessingState};

use gpui::Context;

/// Whether a failed force-remove may be confirmed once more: only when the hook
/// refused it, not when anything else did.
fn refused_by_failed_hook(error: &str) -> bool {
    error.contains(okena_core::api::BEFORE_REMOVE_HOOK_FAILED)
}

impl CloseWorktreeDialog {
    pub(super) fn execute(&mut self, cx: &mut Context<Self>) {
        if self.processing != ProcessingState::Idle || self.loading_info {
            return;
        }
        self.error_message = None;
        self.show_force_remove = false;
        self.confirm_past_failed_hook = false;
        // Single generic working state — the per-step pipeline now runs on the
        // daemon, so the dialog no longer drives stash/rebase/merge progress.
        self.processing = ProcessingState::Working;
        cx.notify();

        // Optimistically mark the project "closing" so the sidebar row shows a
        // busy/dimmed state immediately, covering the daemon-side before_remove
        // hook + removal window. On success the mirror drops the project (the
        // row vanishes); on dispatch failure we clear the flag below.
        let client_project_id = self.client_project_id.clone();
        self.workspace.update(cx, |ws, wcx| {
            ws.mark_closing_project(&client_project_id);
            wcx.notify();
        });

        let client = self.client.clone();
        let project_id = self.daemon_project_id.clone();
        let merge = self.merge_enabled;
        let stash = self.stash_enabled;
        let fetch = self.fetch_enabled;
        let push = self.push_enabled;
        let delete_branch = self.delete_branch_enabled;

        cx.spawn(async move |this, cx| {
            let result = smol::unblock(move || {
                client.post_action(okena_core::api::ActionRequest::CloseWorktree {
                    project_id,
                    merge,
                    stash,
                    fetch,
                    push,
                    delete_branch,
                })
            })
            .await;

            let _ = this.update(cx, |this, cx| match result {
                Ok(_) => {
                    // Daemon completed the close (or deferred it behind a visible
                    // before_remove hook PTY); the removal mirrors back.
                    this.close(cx);
                }
                Err(e) => {
                    // Dispatch never reached the daemon — clear the optimistic
                    // closing flag so the row isn't stuck busy.
                    let pid = this.client_project_id.clone();
                    this.workspace.update(cx, |ws, wcx| {
                        ws.finish_closing_project(&pid);
                        wcx.notify();
                    });
                    this.error_message = Some(e);
                    // Only an orphaned checkout can be helped by force-deleting
                    // the directory; for every other failure the button would be
                    // a destructive dead end.
                    this.show_force_remove = this.is_orphaned;
                    this.processing = ProcessingState::Idle;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Destructive fallback for an orphaned worktree: delete the checkout
    /// outright and drop the project. Reachable only after the standard close
    /// has failed — see `show_force_remove`. A failed `before_worktree_remove`
    /// hook refuses it until the user confirms once more.
    pub(super) fn force_remove(&mut self, cx: &mut Context<Self>) {
        if self.processing != ProcessingState::Idle {
            return;
        }
        self.error_message = None;
        self.processing = ProcessingState::Working;
        cx.notify();

        let client_project_id = self.client_project_id.clone();
        self.workspace.update(cx, |ws, wcx| {
            ws.mark_closing_project(&client_project_id);
            wcx.notify();
        });

        let client = self.client.clone();
        let project_id = self.daemon_project_id.clone();
        let ignore_failed_hook = self.confirm_past_failed_hook;

        cx.spawn(async move |this, cx| {
            let result = smol::unblock(move || {
                client.post_action(okena_core::api::ActionRequest::ForceRemoveWorktreeProject {
                    project_id,
                    ignore_failed_hook,
                })
            })
            .await;

            let _ = this.update(cx, |this, cx| match result {
                Ok(_) => this.close(cx),
                Err(e) => {
                    this.confirm_past_failed_hook = refused_by_failed_hook(&e);
                    let pid = this.client_project_id.clone();
                    this.workspace.update(cx, |ws, wcx| {
                        ws.finish_closing_project(&pid);
                        wcx.notify();
                    });
                    this.error_message = Some(e);
                    this.processing = ProcessingState::Idle;
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::refused_by_failed_hook;

    #[test]
    fn only_a_failed_hook_can_be_confirmed_past() {
        assert!(refused_by_failed_hook(
            r#"Server returned 400 Bad Request: {"error":"before_worktree_remove hook failed: Hook failed (exit 1): no; worktree not removed"}"#
        ));
        assert!(!refused_by_failed_hook(
            r#"Server returned 400 Bad Request: {"error":"terminal teardown failed: its processes could not be verified as stopped"}"#
        ));
    }
}
