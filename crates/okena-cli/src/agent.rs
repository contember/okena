//! Native lifecycle reporting, including Windows panes without a Unix slave PTY.

use crate::{api_action, api_get, ensure_token, resolve};
use okena_core::api::{ActionRequest, StateResponse};
use serde_json::{Value, json};
use std::io::Read as _;

/// Handle hooks before either binary performs startup bookkeeping. Profile
/// discovery is read-only and a hook outside an Okena pane is a silent no-op.
pub fn try_handle_report(startup: &crate::StartupArgs) -> Option<i32> {
    use clap::Parser as _;
    let filtered = startup.cli_args.as_ref()?;
    if filtered.get(1).map(String::as_str) != Some("agent")
        || filtered.get(2).map(String::as_str) != Some("report")
    {
        return None;
    }
    if std::env::var("OKENA_TERMINAL_ID")
        .ok()
        .is_none_or(|id| !okena_core::agent_session::is_uuid_like(&id))
    {
        return Some(0);
    }
    let result = (|| {
        let cli =
            crate::parser::Cli::try_parse_from(filtered).map_err(|error| error.to_string())?;
        let profile = startup.profile.clone();
        let paths = okena_core::profiles::resolve_existing_profile(profile)
            .map_err(|error| error.to_string())?;
        okena_core::profiles::init_profile(paths);
        Ok::<i32, String>(crate::dispatch(cli))
    })();
    if let Err(error) = result {
        eprintln!("okena agent report: {error}");
    }
    Some(0)
}

/// A hook must never block the agent on missing Okena, invalid input or an older
/// daemon. It emits no stdout (which agents interpret as hook instructions).
pub fn cli_report(agent: &str) -> i32 {
    if let Err(error) = report(agent) {
        eprintln!("okena agent report: {error}");
    }
    0
}

fn report(agent: &str) -> Result<(), String> {
    let Some(terminal_id) = std::env::var("OKENA_TERMINAL_ID").ok() else {
        return Ok(());
    };
    // Avoid reading prompts or tool payloads: the native hook consumes only a
    // bounded SessionStart event and sends just the identity-related fields.
    const LIMIT: u64 = 64 * 1024;
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > LIMIT {
        return Err("hook input exceeds 64 KiB".into());
    }
    let event: Value = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    let Some(action) = hook_action(agent, &terminal_id, &event)? else {
        return Ok(());
    };
    let response = crate::claude_remote::send_to_daemon("/v1/actions", |client, url| {
        client
            .post(url)
            .timeout(std::time::Duration::from_secs(3))
            .json(&action)
    })?;
    if !response.status().is_success() {
        return Err(format!("daemon returned {}", response.status()));
    }
    Ok(())
}

fn hook_action(
    agent: &str,
    terminal_id: &str,
    event: &Value,
) -> Result<Option<ActionRequest>, String> {
    if !okena_core::agent_session::is_uuid_like(terminal_id) {
        return Err("invalid OKENA_TERMINAL_ID".into());
    }
    if event.get("hook_event_name").and_then(Value::as_str) != Some("SessionStart") {
        return Ok(None);
    }
    Ok(Some(ActionRequest::ReportAgentSession {
        terminal_id: terminal_id.into(),
        agent: agent.into(),
        event: json!({
            "hook_event_name": event["hook_event_name"],
            "session_id": event["session_id"],
            "transcript_path": event["transcript_path"],
            "agent_id": event["agent_id"],
        }),
    }))
}

/// Inspect the remembered identity without spawning a terminal or an agent.
pub fn cli_show(terminal: &str) -> i32 {
    let result = (|| {
        let token = ensure_token()?;
        let state: StateResponse = serde_json::from_str(&api_get("/v1/state", &token)?)
            .map_err(|error| error.to_string())?;
        let terminal_id = resolve::resolve_terminal_id(&state, terminal)?;
        let body = serde_json::to_string(&ActionRequest::GetAgentSession { terminal_id })
            .map_err(|error| error.to_string())?;
        api_action(&token, &body)
    })();
    match result {
        Ok(body) => {
            println!("{body}");
            0
        }
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "3b9c1f2a-4d5e-6f70-8a9b-0c1d2e3f4a5b";

    #[test]
    fn hook_forwards_only_identity_fields_and_keeps_subagent_marker() {
        let action = hook_action(
            "codex",
            ID,
            &json!({
                "hook_event_name":"SessionStart", "session_id":ID,
                "agent_id":"child", "prompt":"private", "cwd":"private"
            }),
        )
        .unwrap()
        .unwrap();
        let value = serde_json::to_value(action).unwrap();
        assert_eq!(value["event"]["agent_id"], "child");
        assert!(value["event"].get("prompt").is_none());
        assert!(value["event"].get("cwd").is_none());
    }

    #[test]
    fn late_end_events_are_noops_and_invalid_terminal_ids_are_rejected() {
        assert!(
            hook_action("codex", ID, &json!({"hook_event_name":"SessionEnd"}))
                .unwrap()
                .is_none()
        );
        assert!(
            hook_action(
                "codex",
                "wrong;tid=other",
                &json!({"hook_event_name":"SessionStart"})
            )
            .is_err()
        );
    }
}
