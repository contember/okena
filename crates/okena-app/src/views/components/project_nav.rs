//! Getting from a panel to a project: focusing it, or opening its diff.
//!
//! Every panel that lists checkouts — an agent session's, a project's, a task's
//! detail — offers the same two ways out of it, and each had grown its own copy.
//! Free functions over the handles a host already holds, because the hosts are
//! different types.

use crate::workspace::focus::FocusManager;
use crate::workspace::state::{WindowId, Workspace};
use gpui::*;
use okena_workspace::request_broker::RequestBroker;
use okena_workspace::requests::{OverlayRequest, ProjectOverlay, ProjectOverlayKind};

/// Focus a project in the terminal workspace, leaving any harness view.
///
/// Leaving the harness view is the point: focusing something while a view
/// still covered the main area would look like nothing happened.
pub fn focus_project(
    workspace: &Entity<Workspace>,
    focus_manager: &Entity<FocusManager>,
    window_id: WindowId,
    project_id: &str,
    cx: &mut App,
) {
    let workspace = workspace.clone();
    let project_id = project_id.to_string();
    focus_manager.update(cx, |fm, cx| {
        workspace.update(cx, |ws, cx| {
            ws.set_focused_project_individual(fm, Some(project_id), cx);
        });
        cx.notify();
    });
    okena_workspace::harness_state::set_active_harness(window_id, None, cx);
}

/// How long a just-started session may take to reach this window.
const ARRIVAL_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
const ARRIVAL_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// The id this client knows a daemon's project by: `remote:<connection>:<id>`.
/// An id already in that form is kept.
pub fn client_project_id(connection_id: &str, daemon_id: &str) -> String {
    if daemon_id.starts_with("remote:") {
        daemon_id.to_string()
    } else {
        okena_transport::client::make_prefixed_id(connection_id, daemon_id)
    }
}

/// Focus a session a daemon just started, by the id that daemon answered.
///
/// Two things stood between a start and landing in its session: the reply
/// carries the daemon's own id, which this window knows with its
/// connection's prefix, and the reply can arrive before the snapshot that
/// carries the session. So the id is prefixed, and the session is waited
/// for (up to [`ARRIVAL_WAIT`]) before it is focused.
pub fn focus_started(
    workspace: &Entity<Workspace>,
    focus_manager: &Entity<FocusManager>,
    window_id: WindowId,
    connection_id: &str,
    daemon_id: &str,
    cx: &mut App,
) {
    let id = client_project_id(connection_id, daemon_id);
    if workspace.read(cx).project(&id).is_some() {
        return focus_project(workspace, focus_manager, window_id, &id, cx);
    }
    let (workspace, focus_manager) = (workspace.clone(), focus_manager.clone());
    cx.spawn(async move |cx| {
        let tries = ARRIVAL_WAIT.as_millis() / ARRIVAL_POLL.as_millis();
        for _ in 0..tries {
            cx.background_executor().timer(ARRIVAL_POLL).await;
            let mut done = false;
            cx.update(|cx| {
                if workspace.read(cx).project(&id).is_some() {
                    focus_project(&workspace, &focus_manager, window_id, &id, cx);
                    done = true;
                }
            });
            if done {
                return;
            }
        }
        log::warn!("[agents] started session {id} never reached this window; not focused");
    })
    .detach();
}

/// Show what changed in a checkout: in `mode`, or the uncommitted changes.
pub fn open_diff(
    request_broker: &Entity<RequestBroker>,
    project_id: &str,
    mode: Option<okena_core::types::DiffMode>,
    cx: &mut App,
) {
    request_broker.update(cx, |broker, cx| {
        broker.push_overlay_request(
            OverlayRequest::Project(ProjectOverlay {
                project_id: project_id.to_string(),
                kind: ProjectOverlayKind::DiffViewer {
                    file: None,
                    mode,
                    commit_message: None,
                    commits: None,
                    commit_index: None,
                },
            }),
            cx,
        );
    });
}

#[cfg(test)]
mod tests {
    use super::client_project_id;

    #[test]
    fn a_daemons_id_is_known_here_by_its_connections_prefix() {
        assert_eq!(
            client_project_id("local-daemon", "abc"),
            "remote:local-daemon:abc"
        );
        assert_eq!(
            client_project_id("local-daemon", "remote:devbox:abc"),
            "remote:devbox:abc"
        );
    }
}
