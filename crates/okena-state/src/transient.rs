//! Transient (non-persisted) state types.

/// Which edge zone the user dropped onto during pane drag-and-drop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropZone {
    Top,
    Bottom,
    Left,
    Right,
    Center,
}

/// State for focused terminal (for visual indicator)
#[derive(Clone, Debug, PartialEq)]
pub struct FocusedTerminalState {
    pub project_id: String,
    pub layout_path: Vec<usize>,
}

/// A branch the close of a worktree merged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergedBranch {
    pub name: String,
    /// The commit it was on before the close rebased it. The remote branch still
    /// holds these commits, not the rebased ones.
    pub tip_before_rebase: String,
}

/// Pending worktree close operation waiting for a hook to complete.
#[derive(Clone, Debug)]
pub struct PendingWorktreeClose {
    pub project_id: String,
    pub hook_terminal_id: String,
    /// Whether an earlier phase of this close actually stashed. Drives the
    /// post-stash guard, which must refuse a checkout that turned dirty again.
    pub did_stash: bool,
    /// The merged branch to delete, when the close was asked to. Git refuses
    /// while the checkout still holds it, so it happens after the removal.
    /// Recorded before the hook, which may switch the checkout to another one.
    pub branch_to_delete: Option<MergedBranch>,
}
