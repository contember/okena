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
    // focused project. Require the exact existing owner of the terminal.
    let Some(project_id) = ws.find_project_id_owning_terminal(terminal_id) else {
        return ActionResult::Err(format!("terminal not found: {terminal_id}"));
    };
    // Attachment is lazy after a daemon restart: a pane no client has opened
    // yet still records its identity, which `ensure_terminal` loads later.
    let terminal = terminals.lock().get(terminal_id).cloned();
    let current = match terminal {
        Some(terminal) => {
            terminal.report_agent_session(session);
            terminal.agent_session()
        }
        // Same rule as the OSC sidecar: a repeat report without a path keeps the known one.
        None => {
            let mut session = session;
            if session.transcript_path.is_none()
                && let Some(stored) = ws.agent_session(&project_id, terminal_id)
                && stored.is_same_session(&session)
            {
                session.transcript_path = stored.transcript_path;
            }
            Some(session)
        }
    };
    if let Some(current) = current {
        ws.set_agent_session(&project_id, terminal_id, current, cx);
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
    fn reporting_to_an_unattached_pane_records_identity_without_creating_it() {
        stub_registry();
        let mut ws = workspace_with_terminal(ShellType::Default, None, Some("terminal"), None);
        let terminals: TerminalsRegistry = Arc::new(Default::default());
        let event = serde_json::json!({
            "hook_event_name":"SessionStart", "session_id":FIRST
        });
        assert!(matches!(
            report(&mut ws, &terminals, "closed", "codex", &event, &mut TestCx),
            ActionResult::Err(_)
        ));
        assert!(ws.data().agent_session_history.is_empty());
        // Only a path that is absolute on this platform is recorded.
        let transcript = if cfg!(windows) {
            r"C:\t\first.jsonl"
        } else {
            "/t/first.jsonl"
        };
        let with_path = serde_json::json!({
            "hook_event_name":"SessionStart", "session_id":FIRST,
            "transcript_path":transcript
        });
        for event in [&with_path, &event] {
            assert!(matches!(
                report(&mut ws, &terminals, "terminal", "codex", event, &mut TestCx),
                ActionResult::Ok(None)
            ));
        }
        assert!(terminals.lock().is_empty(), "reporting attaches nothing");
        let ActionResult::Ok(Some(info)) =
            show(&ws, &terminals, "terminal", &AppSettings::default())
        else {
            panic!("expected diagnostics");
        };
        assert_eq!(info["attached"], false);
        assert_eq!(info["session"]["session_id"], FIRST);
        assert_eq!(
            info["session"]["transcript_path"], transcript,
            "a repeat report without a path keeps the known one"
        );
        assert!(terminals.lock().is_empty());
    }
}
