//! What okena knows about OpenCode (`opencode`, v2) that more than one crate
//! needs: how a launch names its session, how it is handed a model, and what
//! its permission prompt looks like on screen.
//!
//! OpenCode's TUI takes no model or config flag (`opencode --help`: only
//! `--standalone`, `--server`, `--auto`, `--continue`, `--session`, `--prompt`
//! and a *directory* positional). Extra config comes from the environment:
//! `OPENCODE_CONFIG` (a file) and `OPENCODE_CONFIG_CONTENT` (inline JSON), both
//! layered over the user's own config, and only read by a private server
//! (`--standalone`) — the shared background service ignores the client's
//! environment. A launch carries those variables as
//! [`env_arg`](crate::env_arg) arguments.

use crate::env_arg;

/// Inline config layered over the user's own; okena puts the launch's model
/// here.
pub const CONFIG_CONTENT_VAR: &str = "OPENCODE_CONFIG_CONTENT";

/// A config file layered over the user's own; okena's MCP server and status
/// plugin are handed over here.
pub const CONFIG_FILE_VAR: &str = "OPENCODE_CONFIG";

/// The argument that runs a launch on `model` (`provider/model`).
pub fn model_arg(model: &str) -> String {
    env_arg::arg(
        CONFIG_CONTENT_VAR,
        &serde_json::json!({ "model": model }).to_string(),
    )
}

/// The model a launch's arguments run it on: the `model` of its inline
/// config, else a `--model`/`-m` a person put in its extra arguments (which
/// `opencode run` and `opencode mini` take).
pub fn model_in(args: &[String]) -> Option<String> {
    if let Some(model) = env_arg::value_of(args, CONFIG_CONTENT_VAR)
        .and_then(|content| serde_json::from_str::<serde_json::Value>(content).ok())
        .and_then(|config| config.get("model")?.as_str().map(str::to_string))
    {
        return Some(model);
    }
    let mut it = args.iter().map(|a| a.trim());
    while let Some(arg) = it.next() {
        if arg == "--model" || arg == "-m" {
            return it.next().map(str::to_string);
        }
        if let Some(m) = arg.strip_prefix("--model=") {
            return Some(m.to_string());
        }
    }
    None
}

/// A new session id in OpenCode's own shape, for `--session <id>`, which
/// creates the session when it does not exist yet.
///
/// OpenCode's ids are `ses_` + 12 hex digits of the inverted creation time
/// (so newer sorts first) + 14 base62 characters. Only the `ses` prefix is
/// checked by OpenCode; the rest follows its generator so a session okena
/// names sorts among the ones OpenCode names.
pub fn new_session_id() -> String {
    const BASE62: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default();
    let time = !(millis.wrapping_mul(0x1000).wrapping_add(1)) & 0xffff_ffff_ffff;
    let mut random = [0u8; 14];
    if getrandom::getrandom(&mut random).is_err() {
        // Still unique per launch with the time above; only less random.
        random = (millis as u128 ^ u128::from(std::process::id()))
            .to_le_bytes()[..14]
            .try_into()
            .unwrap_or_default();
    }
    let tail: String = random
        .iter()
        .map(|b| BASE62[*b as usize % 62] as char)
        .collect();
    format!("ses_{time:012x}{tail}")
}

/// The session a launch's arguments name (`--session <id>` / `-s <id>`).
pub fn session_in(args: &[String]) -> Option<&str> {
    args.windows(2)
        .find(|w| matches!(w[0].as_str(), "--session" | "-s"))
        .map(|w| w[1].as_str())
        .filter(|id| crate::agent_session::is_opencode_session_id(id))
}

/// Whether OpenCode's screen shows its permission prompt: the "Permission
/// required" panel with its "Allow once" / "Always allow" / "Reject" choices
/// (strings of the v2 TUI). A fallback for when no plugin reports it.
pub fn screen_asks_permission(screen: &str) -> bool {
    screen.contains("Permission required")
        && (screen.contains("Allow once") || screen.contains("Always allow"))
        && screen.contains("Reject")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_model_round_trips_through_the_inline_config() {
        let args = vec!["--standalone".to_string(), model_arg("anthropic/claude-x")];
        assert_eq!(model_in(&args).as_deref(), Some("anthropic/claude-x"));
        assert_eq!(
            crate::env_arg::parse(&args[1]),
            Some((CONFIG_CONTENT_VAR, r#"{"model":"anthropic/claude-x"}"#))
        );
    }

    #[test]
    fn a_model_in_the_extra_arguments_is_found() {
        assert_eq!(
            model_in(&strings(&["--model", "a/b"])).as_deref(),
            Some("a/b")
        );
        assert_eq!(model_in(&strings(&["-m", "a/b"])).as_deref(), Some("a/b"));
        assert_eq!(model_in(&strings(&["--model=a/b"])).as_deref(), Some("a/b"));
        assert_eq!(model_in(&strings(&["--auto"])), None);
    }

    #[test]
    fn new_ids_are_opencode_session_ids_and_newer_sorts_first() {
        let a = new_session_id();
        assert!(crate::agent_session::is_opencode_session_id(&a), "{a}");
        assert_eq!(a.len(), "ses_".len() + 26);
        std::thread::sleep(std::time::Duration::from_millis(3));
        let b = new_session_id();
        assert!(b < a, "{b} sorts before {a}");
    }

    #[test]
    fn the_named_session_is_read_back() {
        let id = "ses_d907ed477ffelCJALFVYoYh743";
        assert_eq!(
            session_in(&strings(&["--standalone", "--session", id, "--prompt", "x"])),
            Some(id)
        );
        assert_eq!(session_in(&strings(&["-s", id])), Some(id));
        assert_eq!(session_in(&strings(&["--session", "$(x)"])), None);
        assert_eq!(session_in(&strings(&["--continue"])), None);
    }

    #[test]
    fn the_permission_prompt_is_recognized_on_screen() {
        let screen = "┃ Permission required\n┃ Edit src/main.rs\n┃ Allow once  Always allow  Reject";
        assert!(screen_asks_permission(screen));
        assert!(!screen_asks_permission("Build · gemini  ctrl+p commands"));
        // The words alone in a conversation are not the prompt.
        assert!(!screen_asks_permission("Permission required to push"));
    }
}
