use std::sync::Arc;

use okena_state::{ProjectData, WorkspaceData};
use okena_terminal::backend::TerminalBackend;
use okena_terminal::shell_config::ShellType;
use okena_terminal::terminal::TerminalTransport;
use okena_workspace::persistence::AppSettings;
use parking_lot::Mutex;

pub(crate) struct StubTransport;

impl TerminalTransport for StubTransport {
    fn send_input(&self, _terminal_id: &str, _data: &[u8]) {}
    fn resize(&self, _terminal_id: &str, _cols: u16, _rows: u16) {}
    fn uses_mouse_backend(&self) -> bool {
        false
    }
}

pub(crate) struct StubBackend;

impl TerminalBackend for StubBackend {
    fn transport(&self) -> Arc<dyn TerminalTransport> {
        Arc::new(StubTransport)
    }

    fn create_terminal(&self, _cwd: &str, _shell: Option<&ShellType>) -> anyhow::Result<String> {
        anyhow::bail!("stub backend: create_terminal not supported")
    }

    fn reconnect_terminal(
        &self,
        _terminal_id: &str,
        _cwd: &str,
        _shell: Option<&ShellType>,
    ) -> anyhow::Result<String> {
        anyhow::bail!("stub backend: reconnect_terminal not supported")
    }

    fn kill(&self, _terminal_id: &str) {}

    fn capture_buffer(&self, _terminal_id: &str) -> Option<std::path::PathBuf> {
        None
    }

    fn supports_buffer_capture(&self) -> bool {
        false
    }

    fn is_remote(&self) -> bool {
        false
    }

    fn get_shell_pid(&self, _terminal_id: &str) -> Option<u32> {
        None
    }

    fn get_service_pids(&self, _terminal_id: &str) -> Vec<u32> {
        Vec::new()
    }
}

/// `TerminalBackend` that records every `kill`ed id so a test can assert a
/// removed project's PTYs are torn down.
pub(crate) struct RecordingBackend {
    pub(crate) killed: Arc<Mutex<Vec<String>>>,
}

impl TerminalBackend for RecordingBackend {
    fn transport(&self) -> Arc<dyn TerminalTransport> {
        Arc::new(StubTransport)
    }

    fn create_terminal(&self, _cwd: &str, _shell: Option<&ShellType>) -> anyhow::Result<String> {
        anyhow::bail!("recording backend: create_terminal not supported")
    }

    fn reconnect_terminal(
        &self,
        _terminal_id: &str,
        _cwd: &str,
        _shell: Option<&ShellType>,
    ) -> anyhow::Result<String> {
        anyhow::bail!("recording backend: reconnect_terminal not supported")
    }

    fn kill(&self, terminal_id: &str) {
        self.killed.lock().push(terminal_id.to_string());
    }

    fn capture_buffer(&self, _terminal_id: &str) -> Option<std::path::PathBuf> {
        None
    }

    fn supports_buffer_capture(&self) -> bool {
        false
    }

    fn is_remote(&self) -> bool {
        false
    }

    fn get_shell_pid(&self, _terminal_id: &str) -> Option<u32> {
        None
    }

    fn get_service_pids(&self, _terminal_id: &str) -> Vec<u32> {
        Vec::new()
    }
}

pub(crate) fn empty_workspace_data() -> WorkspaceData {
    WorkspaceData {
        version: 1,
        agent_session_history: Default::default(),
        dismissed_worktree_paths: Vec::new(),
        projects: Vec::new(),
        project_order: Vec::new(),
        folders: Vec::new(),
        service_panel_heights: Default::default(),
        hook_panel_heights: Default::default(),
        main_window: Default::default(),
        extra_windows: Vec::new(),
    }
}

pub(crate) fn default_settings() -> AppSettings {
    serde_json::from_value::<AppSettings>(serde_json::json!({})).expect("defaults")
}

pub(crate) fn plain_project(id: &str, path: &str) -> ProjectData {
    ProjectData {
        space_id: okena_core::spaces::default_space_id(),
        task_ref: None,
        also_tasks: Vec::new(),
        repo_ids: Vec::new(),
        started_by: None,
        agent: None,
        spec_change: None,
        knowledge_root: None,
        project_scan: None,
        task_draft: None,
        custom_session: None,
        agent_purpose: None,
        context_projects: Vec::new(),
        closed_at: None,
        agent_usage: None,
        verification_runs: Vec::new(),
        id: id.to_string(),
        name: id.to_string(),
        path: path.to_string(),
        layout: None,
        terminal_names: Default::default(),
        status: None,
        hidden_terminals: Default::default(),
        worktree_info: None,
        worktree_ids: Vec::new(),
        folder_color: Default::default(),
        hooks: Default::default(),
        connection_id: None,
        service_terminals: Default::default(),
        agent_sessions: Default::default(),
        default_shell: None,
        hook_terminals: Default::default(),
        pinned: false,
        last_activity_at: None,
        is_creating: false,
        is_closing: false,
        creating_progress: None,
    }
}
