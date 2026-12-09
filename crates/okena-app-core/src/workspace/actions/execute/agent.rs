//! Conversation identity is owned by the daemon, independently of a GUI view.

use super::{ActionResult, AppSettings, Workspace};
use okena_terminal::TerminalsRegistry;
use okena_workspace::context::WorkspaceCx;

pub(super) fn report(
    ws: &mut Workspace,
    terminals: &TerminalsRegistry,
    terminal_id: &str,
    agent: &str,
    event: &serde_json::Value,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    let Some(harness) = okena_core::agent_harness::for_agent(agent) else {
        return ActionResult::Err(format!("unknown agent harness: {agent}"));
    };
    let Some(session) = harness.session_from_hook(event) else {
        return ActionResult::Ok(None);
    };
    // A hook must never materialize a closed pane or attribute a session to a
    // focused project. Require the exact existing owner and live terminal.
    let Some(project_id) = ws.find_project_id_owning_terminal(terminal_id) else {
        return ActionResult::Err(format!("terminal not found: {terminal_id}"));
    };
    let Some(terminal) = terminals.lock().get(terminal_id).cloned() else {
        return ActionResult::Err(format!("terminal not attached: {terminal_id}"));
    };
    terminal.report_agent_session(session);
    if let Some(merged) = terminal.agent_session() {
        ws.set_agent_session(&project_id, terminal_id, merged, cx);
    }
    ActionResult::Ok(None)
}

pub(super) fn show(
    ws: &Workspace,
    terminals: &TerminalsRegistry,
    terminal_id: &str,
    settings: &AppSettings,
) -> ActionResult {
    let Some(project_id) = ws.find_project_id_owning_terminal(terminal_id) else {
        return ActionResult::Err(format!("terminal not found: {terminal_id}"));
    };
    let terminal = terminals.lock().get(terminal_id).cloned();
    let session = terminal
        .as_ref()
        .and_then(|terminal| terminal.agent_session())
        .or_else(|| ws.agent_session(&project_id, terminal_id));
    let resumable = session.as_ref().is_some_and(|session| {
        okena_core::agent_harness::resume_command_line(
            session,
            std::path::Path::new(
                &ws.project(&project_id)
                    .map(|p| p.path.as_str())
                    .unwrap_or_default(),
            ),
        )
        .is_some()
    });
    ActionResult::Ok(Some(serde_json::json!({
        "terminal_id": terminal_id,
        "project_id": project_id,
        "attached": terminal.is_some(),
        "session": session,
        "resumable": resumable,
        "auto_resume": settings.auto_resume_agent_sessions,
    })))
}

#[cfg(test)]
mod tests {
    use super::super::{
        agent_resume_tests::stub_registry,
        reconnect_shell_tests::{RecordingBackend, TestCx, workspace_with_terminal},
    };
    use super::*;
    use okena_core::api::ActionRequest;
    use okena_terminal::{
        backend::TerminalBackend,
        shell_config::ShellType,
        terminal::{Terminal, TerminalSize},
    };
    use std::sync::Arc;

    const FIRST: &str = "11111111-2222-3333-4444-555555555555";
    const NEXT: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

    #[test]
    fn report_action_persists_the_new_root_and_rejects_late_or_child_reports() {
        stub_registry();
        for agent in ["claude-code", "codex"] {
            let mut ws = workspace_with_terminal(ShellType::Default, None, Some("terminal"), None);
            let backend = RecordingBackend::default();
            let terminal = Arc::new(Terminal::new(
                "terminal".into(),
                TerminalSize::default(),
                backend.transport(),
                "/project".into(),
            ));
            let terminals: TerminalsRegistry = Arc::new(Default::default());
            terminals.lock().insert("terminal".into(), terminal.clone());
            for (event, id, child) in [
                ("SessionStart", FIRST, None),
                ("SessionStart", NEXT, None),
                ("SessionEnd", FIRST, None),
                ("SessionStart", FIRST, Some("subagent")),
            ] {
                let result = super::super::execute_action(
                    ActionRequest::ReportAgentSession {
                        terminal_id: "terminal".into(),
                        agent: agent.into(),
                        event: serde_json::json!({
                            "hook_event_name":event, "session_id":id, "agent_id":child
                        }),
                    },
                    &mut ws,
                    okena_workspace::state::WindowId::Main,
                    &mut okena_workspace::focus::FocusManager::new(),
                    &backend,
                    &terminals,
                    &AppSettings::default(),
                    &mut TestCx,
                );
                assert!(matches!(result, ActionResult::Ok(_)));
            }
            assert_eq!(terminal.agent_session().unwrap().session_id, NEXT);
            assert_eq!(
                ws.agent_session("project", "terminal").unwrap().session_id,
                NEXT
            );
            assert_eq!(ws.data().agent_session_history.sessions().len(), 2);
            let reloaded: okena_workspace::state::WorkspaceData =
                serde_json::from_slice(&serde_json::to_vec(ws.data()).unwrap()).unwrap();
            assert_eq!(
                reloaded.projects[0].agent_sessions["terminal"].session_id,
                NEXT
            );
            assert!(
                backend.plans.lock().unwrap().is_empty(),
                "reporting does not launch a process"
            );
        }
    }

    #[test]
    fn reporting_to_a_closed_pane_does_not_create_it_and_inspection_is_read_only() {
        stub_registry();
        let mut ws = workspace_with_terminal(ShellType::Default, None, Some("terminal"), None);
        let terminals: TerminalsRegistry = Arc::new(Default::default());
        assert!(matches!(
            report(
                &mut ws,
                &terminals,
                "terminal",
                "codex",
                &serde_json::json!({
                    "hook_event_name":"SessionStart", "session_id":FIRST
                }),
                &mut TestCx
            ),
            ActionResult::Err(_)
        ));
        assert!(ws.data().agent_session_history.is_empty());
        let ActionResult::Ok(Some(info)) =
            show(&ws, &terminals, "terminal", &AppSettings::default())
        else {
            panic!("expected diagnostics");
        };
        assert_eq!(info["attached"], false);
        assert!(info["session"].is_null());
        assert!(terminals.lock().is_empty());
    }
}
