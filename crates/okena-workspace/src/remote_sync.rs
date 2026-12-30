//! Transient remote-sync coordination state.

use std::collections::{HashMap, HashSet};

use okena_core::api::{
    ApiAgentAttachment, ApiFullscreen, ApiGitStatus, ApiServiceInfo, ApiStatusBoard,
};
use okena_layout::LayoutNode;
use okena_state::WindowId;

/// Disabled or unsupported is different from an enabled daemon reporting no ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentRecovery<'a> {
    Unavailable,
    Missing,
    Attached(&'a ApiAgentAttachment),
}

/// Per-project transient remote state populated during state sync.
///
/// Previously these fields lived inside `ProjectData` with `#[serde(skip)]`.
/// Separating them makes persistence semantics obvious at the type level.
#[derive(Clone, Debug, Default)]
pub struct RemoteProjectSnapshot {
    /// Remote service descriptors for this project.
    pub services: Vec<ApiServiceInfo>,
    /// Remote host address (used for port badge URLs).
    pub host: Option<String>,
    /// Last-known git status.
    pub git_status: Option<ApiGitStatus>,
}

/// Transient remote-sync state that lives alongside persistent workspace data.
#[derive(Debug, Default)]
pub struct RemoteSyncState {
    /// Remote project IDs awaiting focus on the next state sync, scoped to the
    /// originating window.
    ///
    /// When a CreateTerminal action is dispatched for a remote project, the
    /// originating window and project ID are recorded here. On that window's
    /// next sync, we detect the new terminal and focus it in the same window.
    pending_focus: HashMap<WindowId, HashMap<String, Vec<String>>>,
    /// Confirmed launches awaiting their exact terminal in a window's snapshot.
    requested_terminal_focus: HashMap<WindowId, PendingTerminalFocus>,
    /// Where each window's focus should land once the daemon confirms a close.
    ///
    /// Closing is a daemon round-trip: the client sends the action, the daemon
    /// mutates the layout, and the new tree arrives in a state sync. The window
    /// resolves its focus intent here (see
    /// [`crate::remote_apply::apply_remote_snapshot`]) rather than at dispatch
    /// time, because until the sync lands the closed pane is still in the tree
    /// and every surviving path may shift. One entry per window — a newer close
    /// supersedes an unresolved older one.
    pending_close_focus: HashMap<WindowId, PendingCloseFocus>,
    /// Per-project remote snapshots keyed by project ID.
    snapshots: HashMap<String, RemoteProjectSnapshot>,
    /// Remote project creates waiting for the created project to appear in a
    /// state sync. The server assigns the project ID, so the client matches
    /// the first newly materialized project by connection/name/path.
    pending_project_visibility: Vec<PendingRemoteProjectVisibility>,
    /// External show/hide requests (e.g. `okena project add --hidden`) for
    /// projects whose daemon snapshot has not reached this client yet: the push
    /// can outrun the state sync. Keyed by prefixed project id, then window;
    /// the latest request per window wins. Applied once when the project
    /// materializes, never persisted.
    requested_project_visibility: HashMap<String, HashMap<WindowId, bool>>,
    /// External placements (`okena worktree add --window`) for projects whose
    /// daemon snapshot has not reached this client yet, keyed by prefixed
    /// project id. Applied once on materialization, never persisted.
    requested_project_placement: HashMap<String, WindowId>,
    /// Fullscreen pushes can arrive before their terminal's snapshot. The latest
    /// request per window waits here until that terminal materializes.
    requested_fullscreen: HashMap<WindowId, ApiFullscreen>,
    /// Client-owned layouts waiting for their daemon projects to materialize,
    /// or retained across a temporary disconnect.
    preserved_project_layouts: HashMap<String, LayoutNode>,
    /// Each daemon's status board from its latest snapshot, keyed by
    /// connection id: the columns its projects' status ids refer to. Absent
    /// for a daemon that predates the field.
    status_boards: HashMap<String, ApiStatusBoard>,
    /// Auto-resume enabled connections only. Never persisted on the client.
    pub(crate) agent_recovery: HashMap<String, HashMap<String, ApiAgentAttachment>>,
    /// Prefixed ids of terminals whose daemon saw Enter, from the latest snapshots.
    pub(crate) submitted_terminals: HashSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingRemoteFocus {
    pub project_id: String,
    pub old_terminal_ids: Vec<String>,
}

#[derive(Debug)]
pub(crate) struct PendingTerminalFocus {
    pub project_id: String,
    pub terminal_id: String,
    pub expand_terminal_list: bool,
    attempts: u8,
}

/// A window's focus intent for an in-flight close.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingCloseFocus {
    /// Project whose layout the close applies to.
    pub project_id: String,
    /// Terminals that must be gone from that layout before the intent applies.
    pub closing_terminal_ids: Vec<String>,
    /// Terminal to focus afterwards, or `None` when the close empties the
    /// project and focus should simply stay on the project itself.
    pub next_terminal_id: Option<String>,
    /// Syncs this intent has waited through, so a close the daemon never
    /// applies (rejected, or the terminal was already gone) can't sit around
    /// waiting to hijack focus later.
    attempts: u8,
}

/// Give up on unresolved focus intents after this many attempts. A sync can
/// fire on any remote-manager notification before the target layout arrives.
const MAX_REMOTE_FOCUS_ATTEMPTS: u8 = 50;

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingRemoteProjectVisibility {
    connection_id: String,
    name: String,
    path: Option<String>,
    window_id: WindowId,
}

impl RemoteSyncState {
    pub fn new() -> Self {
        Self::default()
    }

    // === pending focus ===

    pub fn queue_focus(
        &mut self,
        window_id: WindowId,
        project_id: &str,
        old_terminal_ids: Vec<String>,
    ) {
        self.pending_focus
            .entry(window_id)
            .or_default()
            .entry(project_id.to_string())
            .or_insert(old_terminal_ids);
    }

    /// Drain pending focus project IDs for one window.
    pub fn drain_pending_focus(&mut self, window_id: WindowId) -> Vec<PendingRemoteFocus> {
        self.pending_focus
            .remove(&window_id)
            .map(|projects| {
                projects
                    .into_iter()
                    .map(|(project_id, old_terminal_ids)| PendingRemoteFocus {
                        project_id,
                        old_terminal_ids,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) fn queue_requested_terminal_focus(
        &mut self,
        window_id: WindowId,
        project_id: String,
        terminal_id: String,
        expand_terminal_list: bool,
    ) {
        self.requested_terminal_focus.insert(
            window_id,
            PendingTerminalFocus {
                project_id,
                terminal_id,
                expand_terminal_list,
                attempts: 0,
            },
        );
    }

    pub(crate) fn retry_requested_terminal_focus(
        &mut self,
        window_id: WindowId,
        mut request: PendingTerminalFocus,
    ) {
        request.attempts += 1;
        if request.attempts < MAX_REMOTE_FOCUS_ATTEMPTS {
            self.requested_terminal_focus.insert(window_id, request);
        }
    }

    pub(crate) fn take_requested_terminal_focus(
        &mut self,
        window_id: WindowId,
    ) -> Option<PendingTerminalFocus> {
        self.requested_terminal_focus.remove(&window_id)
    }

    // === pending close focus ===

    pub fn queue_close_focus(
        &mut self,
        window_id: WindowId,
        project_id: &str,
        closing_terminal_ids: Vec<String>,
        next_terminal_id: Option<String>,
    ) {
        self.pending_close_focus.insert(
            window_id,
            PendingCloseFocus {
                project_id: project_id.to_string(),
                closing_terminal_ids,
                next_terminal_id,
                attempts: 0,
            },
        );
    }

    /// Take a window's close-focus intent for resolution against a fresh sync.
    pub fn take_close_focus(&mut self, window_id: WindowId) -> Option<PendingCloseFocus> {
        self.pending_close_focus.remove(&window_id)
    }

    /// Put an intent back because the sync that just landed doesn't reflect the
    /// close yet. Dropped once it has waited too long.
    pub fn retry_close_focus(&mut self, window_id: WindowId, mut pending: PendingCloseFocus) {
        pending.attempts += 1;
        if pending.attempts < MAX_REMOTE_FOCUS_ATTEMPTS {
            self.pending_close_focus.insert(window_id, pending);
        }
    }

    // === pending project visibility ===

    pub fn queue_project_visibility(
        &mut self,
        window_id: WindowId,
        connection_id: &str,
        name: &str,
        path: Option<&str>,
    ) {
        self.pending_project_visibility
            .push(PendingRemoteProjectVisibility {
                connection_id: connection_id.to_string(),
                name: name.to_string(),
                path: path.map(|path| path.to_string()),
                window_id,
            });
    }

    /// Take the spawning window for a newly materialized remote project.
    ///
    /// The exact path is preferred. A unique same-name pending create on the
    /// same connection is accepted only when the path is unknown (remote
    /// worktree create) or may be server-normalized (`~` expansion).
    /// Ambiguous duplicate names stay queued rather than applying visibility
    /// to the wrong project.
    pub fn take_project_visibility(
        &mut self,
        connection_id: &str,
        name: &str,
        path: &str,
    ) -> Option<WindowId> {
        let index = self
            .pending_project_visibility
            .iter()
            .position(|pending| {
                pending.connection_id == connection_id
                    && pending.name == name
                    && pending.path.as_deref() == Some(path)
            })
            .or_else(|| self.unique_project_visibility_name_match(connection_id, name))?;

        Some(self.pending_project_visibility.remove(index).window_id)
    }

    fn unique_project_visibility_name_match(
        &self,
        connection_id: &str,
        name: &str,
    ) -> Option<usize> {
        let mut matches =
            self.pending_project_visibility
                .iter()
                .enumerate()
                .filter(|(_, pending)| {
                    pending.connection_id == connection_id
                        && pending.name == name
                        && pending.allows_name_only_match()
                });
        let (index, _) = matches.next()?;
        if matches.next().is_none() {
            Some(index)
        } else {
            None
        }
    }

    /// Remember an external show/hide request until `project_id` materializes.
    pub fn queue_requested_project_visibility(
        &mut self,
        project_id: &str,
        window_id: WindowId,
        show: bool,
    ) {
        self.requested_project_visibility
            .entry(project_id.to_string())
            .or_default()
            .insert(window_id, show);
    }

    /// Take the show/hide requests waiting for `project_id`, per window.
    pub fn take_requested_project_visibility(
        &mut self,
        project_id: &str,
    ) -> HashMap<WindowId, bool> {
        self.requested_project_visibility
            .remove(project_id)
            .unwrap_or_default()
    }

    /// Remember an external placement until `project_id` materializes.
    pub fn queue_requested_project_placement(&mut self, project_id: &str, window_id: WindowId) {
        self.requested_project_placement
            .insert(project_id.to_string(), window_id);
    }

    /// Take the placement waiting for `project_id`, if any.
    pub fn take_requested_project_placement(&mut self, project_id: &str) -> Option<WindowId> {
        self.requested_project_placement.remove(project_id)
    }

    pub(crate) fn queue_requested_fullscreen(
        &mut self,
        window_id: WindowId,
        request: ApiFullscreen,
    ) {
        self.requested_fullscreen.insert(window_id, request);
    }

    pub(crate) fn take_requested_fullscreen(
        &mut self,
        window_id: WindowId,
    ) -> Option<ApiFullscreen> {
        self.requested_fullscreen.remove(&window_id)
    }

    // === snapshots ===

    /// An enabled daemon can report an empty map before the first session.
    pub fn has_recovery_snapshot(&self) -> bool {
        !self.agent_recovery.is_empty()
    }

    /// Whether the owning daemon saw Enter in this terminal, also before this
    /// desktop started.
    pub fn submitted_input(&self, terminal_id: &str) -> bool {
        self.submitted_terminals.contains(terminal_id)
    }

    /// What the owning daemon knows. `RecoveryHooks::for_terminal` applies the
    /// local setting on top.
    pub fn agent_recovery(&self, terminal_id: &str) -> AgentRecovery<'_> {
        let Some((conn, id)) = terminal_id
            .strip_prefix("remote:")
            .and_then(|s| s.split_once(':'))
        else {
            return AgentRecovery::Unavailable;
        };
        match self.agent_recovery.get(conn) {
            None => AgentRecovery::Unavailable,
            Some(map) => match map.get(id) {
                Some(attachment) => AgentRecovery::Attached(attachment),
                None => AgentRecovery::Missing,
            },
        }
    }

    pub fn snapshot(&self, project_id: &str) -> Option<&RemoteProjectSnapshot> {
        self.snapshots.get(project_id)
    }

    pub fn snapshot_mut(&mut self, project_id: &str) -> &mut RemoteProjectSnapshot {
        self.snapshots.entry(project_id.to_string()).or_default()
    }

    pub fn set_snapshot(&mut self, project_id: &str, snapshot: RemoteProjectSnapshot) {
        self.snapshots.insert(project_id.to_string(), snapshot);
    }

    pub fn remove_snapshot(&mut self, project_id: &str) {
        self.snapshots.remove(project_id);
    }

    // === client presentation ===

    pub fn seed_project_layouts(&mut self, layouts: HashMap<String, LayoutNode>) {
        self.preserved_project_layouts = layouts;
    }

    pub fn preserve_project_layout(&mut self, project_id: String, layout: LayoutNode) {
        self.preserved_project_layouts.insert(project_id, layout);
    }

    pub fn take_project_layout(&mut self, project_id: &str) -> Option<LayoutNode> {
        self.preserved_project_layouts.remove(project_id)
    }

    pub fn preserved_project_layouts(&self) -> &HashMap<String, LayoutNode> {
        &self.preserved_project_layouts
    }

    pub fn remove_project(&mut self, project_id: &str) {
        self.snapshots.remove(project_id);
        self.preserved_project_layouts.remove(project_id);
        self.requested_terminal_focus
            .retain(|_, request| request.project_id != project_id);
        for projects in self.pending_focus.values_mut() {
            projects.remove(project_id);
        }
        self.pending_focus
            .retain(|_, projects| !projects.is_empty());
        self.pending_close_focus
            .retain(|_, pending| pending.project_id != project_id);
        self.requested_fullscreen
            .retain(|_, request| request.project_id != project_id);
    }

    /// Drop cached project presentation after a connection disappears or a
    /// successful snapshot confirms that the project was deleted.
    pub fn prune_project_state(
        &mut self,
        active_connection_ids: &HashSet<String>,
        synced_connection_ids: &HashSet<String>,
        expected_project_ids: &HashSet<String>,
    ) -> Vec<String> {
        let mut known_ids: HashSet<String> = self.snapshots.keys().cloned().collect();
        known_ids.extend(self.preserved_project_layouts.keys().cloned());
        for projects in self.pending_focus.values() {
            known_ids.extend(projects.keys().cloned());
        }

        let mut removed: Vec<String> = known_ids
            .into_iter()
            .filter(|project_id| {
                let Some(connection_id) = remote_connection_id(project_id) else {
                    return false;
                };
                !active_connection_ids.contains(connection_id)
                    || (synced_connection_ids.contains(connection_id)
                        && !expected_project_ids.contains(project_id))
            })
            .collect();
        for project_id in &removed {
            self.remove_project(project_id);
        }
        self.pending_project_visibility
            .retain(|pending| active_connection_ids.contains(&pending.connection_id));
        // Both wait for projects that may never have materialized, so no
        // removed project ID above covers them.
        self.requested_terminal_focus.retain(|_, request| {
            remote_connection_id(&request.project_id)
                .is_none_or(|id| active_connection_ids.contains(id))
        });
        self.requested_fullscreen.retain(|_, request| {
            remote_connection_id(&request.project_id)
                .is_none_or(|id| active_connection_ids.contains(id))
        });
        removed.sort();
        removed
    }

    // === status boards ===

    /// The status board of the daemon behind `connection_id`, if its latest
    /// snapshot carried one.
    pub fn status_board(&self, connection_id: &str) -> Option<&ApiStatusBoard> {
        self.status_boards.get(connection_id)
    }

    /// Every known daemon's status board, keyed by connection id.
    pub fn status_boards(&self) -> &HashMap<String, ApiStatusBoard> {
        &self.status_boards
    }

    /// Record the board a connection's snapshot carried (`None` from an older
    /// daemon forgets any earlier one).
    pub(crate) fn set_status_board(&mut self, connection_id: &str, board: Option<ApiStatusBoard>) {
        match board {
            Some(board) => {
                self.status_boards.insert(connection_id.to_owned(), board);
            }
            None => {
                self.status_boards.remove(connection_id);
            }
        }
    }

    /// Forget the boards of connections that no longer exist.
    pub(crate) fn retain_status_boards(&mut self, active_conn_ids: &HashSet<String>) {
        self.status_boards
            .retain(|connection_id, _| active_conn_ids.contains(connection_id));
    }

    /// Remove all cached remote state whose project ID starts with the prefix.
    pub fn retain_not_starting_with(&mut self, prefix: &str) -> Vec<String> {
        self.requested_terminal_focus
            .retain(|_, request| !request.project_id.starts_with(prefix));
        self.requested_fullscreen
            .retain(|_, request| !request.project_id.starts_with(prefix));
        let mut removed: HashSet<String> = self
            .snapshots
            .keys()
            .chain(self.preserved_project_layouts.keys())
            .filter(|id| id.starts_with(prefix))
            .cloned()
            .collect();
        for projects in self.pending_focus.values() {
            removed.extend(projects.keys().filter(|id| id.starts_with(prefix)).cloned());
        }
        for project_id in &removed {
            self.remove_project(project_id);
        }

        if let Some(connection_id) = prefix
            .strip_prefix("remote:")
            .and_then(|rest| rest.strip_suffix(':'))
        {
            self.pending_project_visibility
                .retain(|pending| pending.connection_id != connection_id);
            self.status_boards.remove(connection_id);
            self.agent_recovery.remove(connection_id);
        }

        let mut removed: Vec<String> = removed.into_iter().collect();
        removed.sort();
        removed
    }
}

pub(crate) fn remote_connection_id(project_id: &str) -> Option<&str> {
    project_id.strip_prefix("remote:")?.split(':').next()
}

impl PendingRemoteProjectVisibility {
    fn allows_name_only_match(&self) -> bool {
        match self.path.as_deref() {
            None => true,
            Some("~") => true,
            Some(path) => path.starts_with("~/"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn pending_focus_drains_only_target_window() {
        let extra = WindowId::Extra(Uuid::new_v4());
        let mut sync = RemoteSyncState::new();

        sync.queue_focus(WindowId::Main, "remote:a:p1", vec!["t1".to_string()]);
        sync.queue_focus(extra, "remote:a:p2", vec!["t2".to_string()]);

        let main_pending = sync.drain_pending_focus(WindowId::Main);
        assert_eq!(
            main_pending,
            vec![PendingRemoteFocus {
                project_id: "remote:a:p1".to_string(),
                old_terminal_ids: vec!["t1".to_string()],
            }]
        );

        assert!(sync.drain_pending_focus(WindowId::Main).is_empty());
        assert_eq!(
            sync.drain_pending_focus(extra),
            vec![PendingRemoteFocus {
                project_id: "remote:a:p2".to_string(),
                old_terminal_ids: vec!["t2".to_string()],
            }]
        );
    }

    #[test]
    fn requested_terminal_focus_expires_after_repeated_misses() {
        let window = WindowId::Extra(Uuid::new_v4());
        let mut sync = RemoteSyncState::new();

        sync.queue_requested_terminal_focus(
            window,
            "remote:a:p1".into(),
            "remote:a:t1".into(),
            false,
        );
        for _ in 0..MAX_REMOTE_FOCUS_ATTEMPTS {
            let request = sync.take_requested_terminal_focus(window).unwrap();
            assert_eq!(request.terminal_id, "remote:a:t1");
            sync.retry_requested_terminal_focus(window, request);
        }
        assert!(sync.take_requested_terminal_focus(window).is_none());
    }

    #[test]
    fn requested_terminal_focus_for_an_unsynced_project_drops_with_its_connection() {
        let window = WindowId::Main;
        let mut sync = RemoteSyncState::new();
        sync.queue_requested_terminal_focus(
            window,
            "remote:a:p1".into(),
            "remote:a:t1".into(),
            true,
        );
        let none = HashSet::new();

        let active = HashSet::from(["a".to_string()]);
        sync.prune_project_state(&active, &none, &none);
        assert!(sync.take_requested_terminal_focus(window).is_some());

        sync.queue_requested_terminal_focus(
            window,
            "remote:a:p1".into(),
            "remote:a:t1".into(),
            true,
        );
        sync.prune_project_state(&none, &none, &none);
        assert!(sync.take_requested_terminal_focus(window).is_none());
    }

    #[test]
    fn pending_project_visibility_drains_matching_create() {
        let extra = WindowId::Extra(Uuid::new_v4());
        let mut sync = RemoteSyncState::new();

        sync.queue_project_visibility(extra, "conn-a", "Project", Some("/repo/project"));

        assert_eq!(
            sync.take_project_visibility("conn-a", "Project", "/repo/project"),
            Some(extra)
        );
        assert_eq!(
            sync.take_project_visibility("conn-a", "Project", "/repo/project"),
            None
        );
    }

    #[test]
    fn pending_project_visibility_accepts_unique_name_match_when_path_changes() {
        let extra = WindowId::Extra(Uuid::new_v4());
        let mut sync = RemoteSyncState::new();

        sync.queue_project_visibility(extra, "conn-a", "Project", Some("~/project"));

        assert_eq!(
            sync.take_project_visibility("conn-a", "Project", "/home/user/project"),
            Some(extra)
        );
    }

    #[test]
    fn pending_project_visibility_keeps_ambiguous_name_matches_queued() {
        let extra_a = WindowId::Extra(Uuid::new_v4());
        let extra_b = WindowId::Extra(Uuid::new_v4());
        let mut sync = RemoteSyncState::new();

        sync.queue_project_visibility(extra_a, "conn-a", "Project", Some("~/a"));
        sync.queue_project_visibility(extra_b, "conn-a", "Project", Some("~/b"));

        assert_eq!(
            sync.take_project_visibility("conn-a", "Project", "/home/user/project"),
            None
        );
        assert_eq!(
            sync.take_project_visibility("conn-a", "Project", "~/a"),
            Some(extra_a)
        );
    }

    #[test]
    fn pending_project_visibility_rejects_name_match_for_absolute_path_mismatch() {
        let extra = WindowId::Extra(Uuid::new_v4());
        let mut sync = RemoteSyncState::new();

        sync.queue_project_visibility(extra, "conn-a", "Project", Some("/repo/a"));

        assert_eq!(
            sync.take_project_visibility("conn-a", "Project", "/repo/b"),
            None
        );
    }

    #[test]
    fn pending_project_visibility_allows_name_match_for_unknown_worktree_path() {
        let extra = WindowId::Extra(Uuid::new_v4());
        let mut sync = RemoteSyncState::new();

        sync.queue_project_visibility(extra, "conn-a", "feature", None);

        assert_eq!(
            sync.take_project_visibility("conn-a", "feature", "/repo/.worktrees/feature"),
            Some(extra)
        );
    }
}
