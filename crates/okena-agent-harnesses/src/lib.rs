//! The built-in [`AgentHarness`] implementations, and the one place they are
//! installed into the process-wide registry.
//!
//! # Why these don't live in the `okena-ext-*` crates
//!
//! They used to. A harness is dispatched by the `agent` id a pane reports over
//! `OSC 9001`, and the natural home looked like the matching extension crate —
//! `okena-ext-claude` for `"claude-code"`, and so on. But those crates depend on
//! `gpui` (they also ship status-bar widgets and a settings view), and the
//! standalone `okena-daemon` binary is CI-gated to be **GPUI-free**. It
//! therefore could not link them, could not install the registry, and its
//! `for_agent()` lookups all returned `None` — auto-resume was a silent no-op in
//! exactly the deployment that owns restore.
//!
//! A harness is pure data — an id and a fixed argv — so it costs nothing to keep
//! it out of the UI crates. This crate is that home: gpui-free, linked by both
//! the desktop binary and the daemon binary, so both resolve the same harnesses.
//!
//! Adding a harness stays additive: implement [`AgentHarness`] here and register
//! it in [`build_registry`].
//!
//! # Relationship to the extension toggle
//!
//! Registration here is **not** gated on the `okena-extensions` enable/disable
//! toggle that `okena-ext-claude` / `okena-ext-codex` carry. That toggle governs
//! their GPUI status-bar widgets and settings view, and it lives behind a GPUI
//! global the daemon cannot read. Resume has its own opt-in — the
//! `auto_resume_agent_sessions` setting, read daemon-side — which is the gate
//! that actually applies to it.

use okena_core::agent_harness::{AgentHarness, AgentHarnessRegistry};
use std::path::Path;
use std::sync::Arc;

/// Claude Code (`claude` CLI). Agent id `"claude-code"` — matches the extension
/// id and the `OKENA_AGENT` the bundled lifecycle plugin sets.
pub struct ClaudeHarness;

impl AgentHarness for ClaudeHarness {
    fn id(&self) -> &str {
        "claude-code"
    }

    fn can_rewrite_resume_args(&self, args: &[String]) -> bool {
        match args {
            [] => true,
            [flag, id] => {
                matches!(flag.as_str(), "--resume" | "-r")
                    && okena_core::agent_session::is_uuid_like(id)
            }
            _ => false,
        }
    }

    fn resume_command(&self, session_id: &str, _cwd: &Path) -> Option<Vec<String>> {
        // `claude --resume <id>` resumes a specific conversation. Claude scopes
        // session lookup to the cwd it runs in, which is exactly the pane's
        // restored working directory — so cwd needs no special handling here.
        // `session_id` is already UUID-validated upstream and is passed as a
        // distinct argv element (never shell-interpolated).
        Some(vec![
            "claude".to_string(),
            "--resume".to_string(),
            session_id.to_string(),
        ])
    }

    fn session_from_hook(
        &self,
        event: &serde_json::Value,
    ) -> Option<okena_core::agent_session::AgentSession> {
        session_start(self.id(), event)
    }
}

/// Codex (`codex` CLI). Agent id `"codex"` — matches the extension id.
///
/// Resumes an explicit conversation, never the last session in a directory.
pub struct CodexHarness;

impl AgentHarness for CodexHarness {
    fn id(&self) -> &str {
        "codex"
    }

    fn can_rewrite_resume_args(&self, args: &[String]) -> bool {
        match args {
            [] => true,
            [flag] => flag == "--no-daemon",
            [command, id] => command == "resume" && okena_core::agent_session::is_uuid_like(id),
            [first, second, id] => {
                ((first == "resume" && second == "--no-daemon")
                    || (first == "--no-daemon" && second == "resume"))
                    && okena_core::agent_session::is_uuid_like(id)
            }
            _ => false,
        }
    }

    fn resume_command(&self, session_id: &str, _cwd: &Path) -> Option<Vec<String>> {
        // Hooks in a shared Codex app-server inherit the first client's pane
        // environment. Keep resumed sessions in their own process so /new
        // continues reporting to the pane that owns this conversation.
        Some(vec![
            "codex".into(),
            "resume".into(),
            "--no-daemon".into(),
            session_id.into(),
        ])
    }

    fn session_from_hook(
        &self,
        event: &serde_json::Value,
    ) -> Option<okena_core::agent_session::AgentSession> {
        session_start(self.id(), event)
    }
}

/// Both agents report a root SessionStart when starting/resuming a conversation
/// or after /new or /clear. Only this event can switch the attachment: a late
/// SessionEnd from the previous conversation must not switch it back. Claude
/// tool hooks can run in subagents carrying the parent's terminal environment.
fn session_start(
    agent: &str,
    event: &serde_json::Value,
) -> Option<okena_core::agent_session::AgentSession> {
    if event.get("hook_event_name")?.as_str()? != "SessionStart"
        || event.get("agent_id").is_some_and(|id| !id.is_null())
    {
        return None;
    }
    let mut labels = std::collections::BTreeMap::from([
        ("agent".into(), agent.into()),
        (
            "session_id".into(),
            event.get("session_id")?.as_str()?.into(),
        ),
    ]);
    if let Some(path) = event.get("transcript_path").and_then(|path| path.as_str()) {
        labels.insert("transcript_path".into(), path.into());
    }
    okena_core::agent_session::AgentSession::from_labels(&labels)
}

/// Build the registry of built-in harnesses.
pub fn build_registry() -> AgentHarnessRegistry {
    let mut registry = AgentHarnessRegistry::new();
    registry.register(Arc::new(ClaudeHarness));
    registry.register(Arc::new(CodexHarness));
    registry
}

/// Install the built-in harnesses process-wide.
///
/// Call once during startup, from every binary that can reach a restore path:
/// the desktop app, `okena --headless`, and the standalone `okena-daemon`.
/// Missing the call is not a compile error — it just makes every resume lookup
/// return `None` — which is why [`okena_core::agent_harness::init`] logs when a
/// second install is ignored.
pub fn install() {
    okena_core::agent_harness::init(build_registry());
}

#[cfg(test)]
mod tests {
    use super::*;

    const UUID: &str = "3b9c1f2a-4d5e-6f70-8a9b-0c1d2e3f4a5b";

    #[test]
    fn claude_resumes_with_a_fixed_argv() {
        assert_eq!(ClaudeHarness.id(), "claude-code");
        assert_eq!(
            ClaudeHarness.resume_command(UUID, Path::new("/proj")),
            Some(vec![
                "claude".to_string(),
                "--resume".to_string(),
                UUID.to_string(),
            ])
        );
    }

    #[test]
    fn codex_resumes_the_exact_conversation() {
        assert_eq!(CodexHarness.id(), "codex");
        assert_eq!(
            CodexHarness.resume_command(UUID, Path::new("/proj")),
            Some(vec![
                "codex".into(),
                "resume".into(),
                "--no-daemon".into(),
                UUID.into()
            ])
        );
    }

    #[test]
    fn root_session_start_supersedes_the_original_resume_id() {
        let next = "11111111-2222-3333-4444-555555555555";
        for harness in [
            &ClaudeHarness as &dyn AgentHarness,
            &CodexHarness as &dyn AgentHarness,
        ] {
            for source in ["startup", "resume", "clear", "compact", "fork"] {
                let event = serde_json::json!({
                    "hook_event_name": "SessionStart", "source": source,
                    "session_id": next, "transcript_path": null
                });
                let session = harness.session_from_hook(&event).expect("root session");
                assert_eq!(session.agent, harness.id());
                assert_eq!(session.session_id, next);
                let argv = harness
                    .resume_command(&session.session_id, Path::new("/proj"))
                    .unwrap();
                assert!(argv.iter().any(|arg| arg == next));
                assert!(!argv.iter().any(|arg| arg == UUID));
            }
        }
    }

    #[test]
    fn stale_end_events_subagents_and_invalid_ids_do_not_replace_the_session() {
        for harness in [
            &ClaudeHarness as &dyn AgentHarness,
            &CodexHarness as &dyn AgentHarness,
        ] {
            for event in [
                serde_json::json!({"hook_event_name":"SessionEnd", "session_id": UUID}),
                serde_json::json!({"hook_event_name":"SubagentStart", "session_id": UUID}),
                serde_json::json!({"hook_event_name":"SessionStart", "session_id": UUID, "agent_id":"child"}),
                serde_json::json!({"hook_event_name":"SessionStart", "session_id":"--last"}),
                serde_json::json!({"hook_event_name":"SessionStart", "tool_input":{"session_id":UUID}}),
            ] {
                assert!(
                    harness.session_from_hook(&event).is_none(),
                    "accepted {event}"
                );
            }
        }
    }

    #[test]
    fn the_registry_resolves_every_built_in_id() {
        let registry = build_registry();
        assert!(registry.get("claude-code").is_some());
        assert!(registry.get("codex").is_some());
        assert!(registry.get("nope").is_none());
    }
}
