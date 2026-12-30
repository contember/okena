//! Inspect user-level SessionStart registrations. A configured hook is not proof
//! of delivery or a resumable conversation. Never execute config content.
use crate::{
    claude_env::claude_pty_env_for_settings,
    remote_sync::{AgentRecovery, RemoteSyncState},
    settings::AppSettings,
};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Agent {
    Codex,
    Claude,
}

impl Agent {
    pub fn id(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude-code",
        }
    }

    fn path(self, settings: &AppSettings) -> Result<PathBuf> {
        let path = match self {
            Self::Codex => std::env::var_os("CODEX_HOME")
                .filter(|s| !s.is_empty())
                // Codex canonicalizes only an explicit CODEX_HOME before
                // using the path in approval keys.
                .map(|dir| -> Result<_> {
                    ensure!(Path::new(&dir).is_absolute(), "CODEX_HOME must be absolute");
                    dunce::canonicalize(dir).context("Cannot resolve CODEX_HOME")
                })
                .transpose()?
                .or_else(|| dirs::home_dir().map(|p| p.join(".codex")))
                .context("Cannot locate Codex home")?
                .join("hooks.json"),
            Self::Claude => {
                let overrides = claude_pty_env_for_settings(settings);
                let dir = match overrides.first() {
                    Some((_, Some(dir))) => PathBuf::from(dir),
                    Some((_, None)) => dirs::home_dir()
                        .context("Cannot locate Claude home")?
                        .join(".claude"),
                    None => std::env::var_os("CLAUDE_CONFIG_DIR")
                        .map(PathBuf::from)
                        .context("Cannot resolve the inherited Claude directory")?,
                };
                dir.join("settings.json")
            }
        };
        ensure!(
            path.is_absolute(),
            "The configuration path must be absolute"
        );
        Ok(path)
    }

    // Installed files hold this exact template. When it changes,
    // `installation` must keep recognizing the previous one.
    // Use this installation, even when neither okena nor okena-cli is on PATH.
    // The reporter reads OKENA_PROFILE from the pane, never from the installer.
    fn group(self, exe: &Path) -> Result<Value> {
        let path = exe.to_str().context("Unsupported executable path")?;
        ensure!(
            exe.is_absolute() && !path.contains(['\n', '\r']),
            "Invalid executable path"
        );
        let id = self.id();
        // Stay silent and succeed even when this executable has moved: agents
        // show a failing hook and feed its stdout to the model.
        let sh = format!(
            "if [ -n \"$OKENA_TERMINAL_ID\" ]; then '{}' agent report {id} >/dev/null 2>&1 || true; fi",
            path.replace('\'', "'\\''")
        );
        let mut handler = json!({
            "type": "command",
            "statusMessage": "Okena session recovery",
            "command": sh,
            "timeout": 5
        });
        if cfg!(windows) {
            // PowerShell treats typographic quotes as delimiters too.
            ensure!(
                !path.contains(['‘', '’', '‚', '‛']),
                "Unsupported quotation mark in executable path"
            );
            // Redirect so PowerShell also waits for Windows GUI-subsystem builds.
            let powershell = format!(
                "if ($env:OKENA_TERMINAL_ID) {{ & '{}' agent report {id} >$null 2>&1 }}; exit 0",
                path.replace('\'', "''")
            );
            match self {
                Self::Codex => handler["commandWindows"] = json!(powershell),
                Self::Claude => {
                    handler["command"] = json!(powershell);
                    handler["shell"] = json!("powershell");
                }
            }
        }
        Ok(json!({"hooks": [handler]}))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Missing,
    Installed,
    NeedsTrust,
    Modified,
    OtherInstallation {
        registered: PathBuf,
        current: PathBuf,
    },
    External,
    Plugin,
    /// `installed` keeps our own registration removable.
    Disabled {
        installed: bool,
    },
    Review,
    Error(String),
}

impl Status {
    pub fn removable(&self) -> bool {
        matches!(
            self,
            Self::Installed
                | Self::NeedsTrust
                | Self::Modified
                | Self::Disabled { installed: true }
        )
    }

    pub fn configured(&self) -> bool {
        matches!(self, Self::Installed | Self::Plugin)
    }

    pub fn warning(&self, agent: Agent) -> &'static str {
        match self {
            Self::Missing => {
                "No saved session. Install the hook in Settings → Terminal → Agent hooks."
            }
            Self::Disabled { .. } => {
                "Hooks are disabled. Enable the hook in /hooks or in the agent settings."
            }
            Self::NeedsTrust => "No saved session. Review Okena session recovery in /hooks.",
            Self::Modified => "The hook changed. Review Okena session recovery again in /hooks.",
            Self::OtherInstallation { .. } => {
                "The hook points to another Okena. Replace it in Settings → Terminal → Agent hooks."
            }
            Self::Error(_) | Self::Review | Self::External => {
                "No saved session. Check Settings → Terminal → Agent hooks."
            }
            _ if agent == Agent::Codex => {
                "No saved session. Send a prompt or reopen this chat with codex resume --no-daemon."
            }
            _ => "No saved session. Check /hooks, then use /resume.",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub agent: Agent,
    pub path: PathBuf,
    pub status: Status,
}

#[derive(Default)]
pub struct RecoveryHooks {
    /// Hide recovery UI immediately, even while a check or daemon update is pending.
    pub enabled: bool,
    pub checks: Vec<Check>,
    pub busy: bool,
    pub recheck: bool,
    pub error: Option<String>,
}

impl RecoveryHooks {
    pub fn inspect(settings: &AppSettings, exe: &Path) -> Vec<Check> {
        [Agent::Codex, Agent::Claude]
            .into_iter()
            .map(|agent| {
                let mut path = PathBuf::new();
                let status = (|| -> Result<Status> {
                    path = agent.path(settings)?;
                    inspect(agent, &path, exe, None)
                })()
                .unwrap_or_else(|e| Status::Error(e.to_string()));
                Check {
                    agent,
                    path,
                    status,
                }
            })
            .collect()
    }

    /// Reject a stale dialog instead of silently editing a different account.
    pub fn apply(settings: &AppSettings, exe: &Path, check: &Check) -> Result<()> {
        let path = check.agent.path(settings)?;
        ensure!(
            path == check.path,
            "The agent configuration path changed. Check again."
        );
        inspect(check.agent, &path, exe, Some(&check.status))?;
        Ok(())
    }

    pub fn for_terminal<'a>(
        &'a self,
        remote: &'a RemoteSyncState,
        id: &str,
    ) -> (AgentRecovery<'a>, &'a [Check]) {
        use okena_transport::client::{LOCAL_DAEMON_CONNECTION_ID, is_remote_terminal};
        if !self.enabled {
            return (AgentRecovery::Unavailable, &[]);
        }
        let checks = if is_remote_terminal(id, LOCAL_DAEMON_CONNECTION_ID) {
            self.checks.as_slice()
        } else {
            &[]
        };
        (remote.agent_recovery(id), checks)
    }
}

const LIMIT: u64 = 4 * 1024 * 1024;

fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_symlink())
}

fn read(path: &Path) -> Result<Option<String>> {
    match std::fs::metadata(path) {
        Ok(meta) => ensure!(meta.is_file(), "Expected a regular file"),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            ensure!(!is_link(path), "The configuration is a broken link");
            return Ok(None);
        }
        Err(e) => return Err(e.into()),
    }
    let mut text = String::new();
    std::fs::File::open(path)?
        .take(LIMIT + 1)
        .read_to_string(&mut text)?;
    ensure!(
        text.len() as u64 <= LIMIT,
        "Configuration file is too large"
    );
    Ok(Some(text))
}

// Keep the rest of the user's document byte-for-byte, including key order,
// escaped strings and numbers. Serde rejects duplicate targeted keys.
#[derive(Deserialize)]
struct Document<'a> {
    #[serde(borrow, default, deserialize_with = "present")]
    hooks: Option<&'a RawValue>,
    #[serde(rename = "disableAllHooks", default)]
    disabled: bool,
    #[serde(rename = "enabledPlugins", default)]
    plugins: Value,
}

#[derive(Deserialize)]
struct Events<'a> {
    #[serde(rename = "SessionStart", borrow, default, deserialize_with = "present")]
    start: Option<&'a RawValue>,
}

// A missing field can be created. Explicit null must fail validation.
fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<&'de RawValue>, D::Error> {
    <&RawValue>::deserialize(d).map(Some)
}

// Codex 0.180 discovery::hook_hash and config::version_for_toml for our
// single, synchronous SessionStart command only. Compare, never grant trust.
fn codex_trust(state: Option<&toml::Value>, mut handler: Value) -> Status {
    use sha2::{Digest, Sha256};
    let field = |key: &str| state.and_then(|s| s.get(key));
    if field("enabled").and_then(toml::Value::as_bool) == Some(false) {
        return Status::Disabled { installed: true };
    }
    let Some(saved) = field("trusted_hash").and_then(toml::Value::as_str) else {
        return Status::NeedsTrust;
    };
    if let Some(command) = handler
        .as_object_mut()
        .and_then(|h| h.remove("commandWindows"))
    {
        handler["command"] = command;
    }
    handler["async"] = json!(false);
    let mut identity = json!({"event_name": "session_start", "hooks": [handler]});
    identity.sort_all_objects();
    let digest = Sha256::digest(identity.to_string().as_bytes());
    if saved == format!("sha256:{digest:x}") {
        Status::Installed
    } else {
        Status::Modified
    }
}

fn inspect(agent: Agent, path: &Path, exe: &Path, edit: Option<&Status>) -> Result<Status> {
    let owned = agent.group(exe)?;
    let source = read(path)?;
    let text = source.as_deref().unwrap_or("{}\n");
    let root: &RawValue =
        serde_json::from_str(text).context("Invalid JSON. Check the file manually.")?;
    ensure!(root.get().starts_with('{'), "Expected a JSON object");
    let doc: Document = serde_json::from_str(text).context("Invalid hook settings")?;
    let events = doc.hooks.map(RawValue::get).unwrap_or("{}");
    ensure!(events.starts_with('{'), "Expected an object under hooks");
    let hooks: Events = serde_json::from_str(events).context("Invalid hook events")?;
    let array = hooks.start.map(RawValue::get).unwrap_or("[]");
    let groups: Vec<&RawValue> =
        serde_json::from_str(array).context("Expected a SessionStart array")?;
    let mut status = Status::Missing;
    let mut registration = None;
    for (i, raw) in groups.iter().enumerate() {
        let group: Value = serde_json::from_str(raw.get()).context("Invalid SessionStart entry")?;
        if let Some(registered) = installation(agent, &group) {
            if registration.replace((i, group)).is_some() {
                // Multiple reporters can target different installations.
                status = Status::Review;
                break;
            }
            status = if registered == exe {
                Status::Installed
            } else {
                Status::OtherInstallation {
                    registered,
                    current: exe.to_owned(),
                }
            };
        } else if let Some(found) = other_hook(agent, &group)?
            && registration.is_none()
        {
            status = found;
        }
    }

    if agent == Agent::Claude {
        if doc.disabled {
            status = Status::Disabled {
                installed: status == Status::Installed,
            };
        } else if status == Status::Missing && doc.plugins["okena-lifecycle@okena"] == true {
            status = Status::Plugin;
        }
    } else {
        let config = read(&path.with_file_name("config.toml"))?.unwrap_or_default();
        let config =
            toml::from_str::<toml::Table>(&config).context("Cannot check Codex config.toml")?;
        if config
            .get("features")
            .and_then(|v| v.get("hooks"))
            .and_then(|v| v.as_bool())
            == Some(false)
        {
            status = Status::Disabled {
                installed: status == Status::Installed,
            };
        } else if status == Status::Installed
            && let Some((i, group)) = &mut registration
        {
            let key = format!("{}:session_start:{i}:0", path.display());
            let state = config
                .get("hooks")
                .and_then(|v| v.get("state"))
                .and_then(|v| v.get(&key));
            status = codex_trust(state, group["hooks"][0].take());
        } else if status == Status::Missing
            && let Some(entries) = config.get("hooks").and_then(|v| v.get("SessionStart"))
        {
            for group in entries
                .as_array()
                .context("Invalid SessionStart in config.toml")?
            {
                if let Some(found) = other_hook(agent, &serde_json::to_value(group)?)? {
                    status = found;
                    break;
                }
            }
        }
    }

    let Some(expected) = edit else {
        return Ok(status);
    };
    ensure!(&status == expected, "Hook settings changed. Check again.");
    let new_group = serde_json::to_string(&owned)?;
    // RawValue borrows its exact span from the original text. Searching for
    // "[]" would also match unrelated arrays earlier in the document.
    let span = |part: &str| {
        let start = part.as_ptr() as usize - text.as_ptr() as usize;
        start..start + part.len()
    };
    let own = || {
        registration
            .as_ref()
            .map(|(i, _)| *i)
            .context("Missing registration")
    };
    let (range, replacement) = match status {
        Status::Missing => {
            if let Some(last) = groups.last() {
                let last = span(last.get());
                let before = &text[..last.start];
                let gap = &before[before.trim_end().len()..];
                (last.end..last.end, format!(",{gap}{new_group}"))
            } else if hooks.start.is_some() {
                (span(array), format!("[{new_group}]"))
            } else if doc.hooks.is_some() {
                let updated = add_key(events, "SessionStart", &format!("[{new_group}]"));
                (span(events), updated)
            } else {
                let value = format!(r#"{{"SessionStart":[{new_group}]}}"#);
                (span(root.get()), add_key(root.get(), "hooks", &value))
            }
        }
        Status::OtherInstallation { .. } => (span(groups[own()?].get()), new_group),
        _ if status.removable() => {
            let index = own()?;
            let entry = span(groups[index].get());
            // Keep the indices used by subsequent Codex approval and enablement keys.
            if agent == Agent::Codex && index + 1 < groups.len() {
                (entry, r#"{"hooks":[]}"#.to_owned())
            } else {
                // One separating comma goes with the entry.
                let range = if index > 0 {
                    span(groups[index - 1].get()).end..entry.end
                } else if let Some(next) = groups.get(1) {
                    entry.start..span(next.get()).start
                } else {
                    entry
                };
                (range, String::new())
            }
        }
        _ => bail!("Only Okena's own registration can be changed here"),
    };
    let mut output = text.to_owned();
    output.replace_range(range, &replacement);
    persist(path, source.as_deref(), &output)?;
    Ok(status)
}

fn add_key(object: &str, key: &str, value: &str) -> String {
    let prefix = object[..object.len() - 1].trim_end();
    let comma = if prefix == "{" { "" } else { "," };
    format!("{prefix}{comma}\n  \"{key}\": {value}\n}}")
}

// Recognize only our complete templates. Never run,
// stat or overwrite a custom command based on its name or a substring.
fn installation(agent: Agent, group: &Value) -> Option<PathBuf> {
    let handler = &group["hooks"][0];
    let path = if cfg!(windows) {
        handler
            .get("commandWindows")
            .unwrap_or(&handler["command"])
            .as_str()?
            .strip_prefix("if ($env:OKENA_TERMINAL_ID) { & '")?
            .rsplit_once("' agent report ")?
            .0
            .replace("''", "'")
    } else {
        handler["command"]
            .as_str()?
            .strip_prefix("if [ -n \"$OKENA_TERMINAL_ID\" ]; then '")?
            .rsplit_once("' agent report ")?
            .0
            .replace("'\\''", "'")
    };
    let mut expected = agent.group(Path::new(&path)).ok()?;
    // The preview wrote the original Unix command even in Windows Codex files.
    // Match that complete group too, including the same path in commandWindows.
    if expected != *group && (!cfg!(windows) || agent == Agent::Codex) {
        expected["hooks"][0]["command"] = json!(format!(
            "if [ -n \"$OKENA_TERMINAL_ID\" ]; then '{}' agent report {}; fi",
            path.replace('\'', "'\\''"),
            agent.id()
        ));
    }
    (expected == *group).then(|| PathBuf::from(path))
}

fn other_hook(agent: Agent, group: &Value) -> Result<Option<Status>> {
    for h in group["hooks"]
        .as_array()
        .context("Invalid SessionStart hook group")?
    {
        if h["type"] != "command" {
            continue;
        }
        let command = if cfg!(windows) && agent == Agent::Codex {
            h.get("commandWindows")
                .or_else(|| h.get("command_windows"))
                .unwrap_or(&h["command"])
        } else {
            &h["command"]
        };
        let Some(command) = command.as_str() else {
            continue;
        };
        if command.contains("okena") && command.contains(&format!("agent report {}", agent.id())) {
            return Ok(Some(
                if !matches!(group["matcher"].as_str(), None | Some("" | "*"))
                    || h.get("if").is_some()
                {
                    Status::Review
                } else {
                    Status::External
                },
            ));
        }
        if h["statusMessage"] == "Okena session recovery" || command.contains("okena-agent-status")
        {
            return Ok(Some(Status::Review));
        }
    }
    Ok(None)
}

// Agents offer no lock. A write between the last read and the rename would be
// lost, so nothing may happen between those two steps.
fn persist(path: &Path, previous: Option<&str>, output: &str) -> Result<()> {
    ensure!(
        output.len() as u64 <= LIMIT,
        "Configuration file is too large"
    );
    // Replace the file behind a dotfiles link, never the link itself.
    let target = if is_link(path) {
        std::fs::canonicalize(path)?
    } else {
        path.to_owned()
    };
    let dir = target.parent().context("Missing settings directory")?;
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(output.as_bytes())?;
    if previous.is_some() {
        let meta = std::fs::metadata(&target)?;
        ensure!(
            !meta.permissions().readonly(),
            "The configuration is read-only"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, fchown};
            ensure!(meta.nlink() == 1, "The configuration has hard links");
            // Before the mode, so no other group can ever read the copy.
            fchown(file.as_file(), Some(meta.uid()), Some(meta.gid()))
                .context("Cannot keep the owner of the configuration")?;
            file.as_file().set_permissions(meta.permissions())?;
        }
    }
    file.as_file().sync_all()?;
    ensure!(
        read(path)?.as_deref() == previous,
        "The file changed. Check again."
    );
    if previous.is_none() {
        file.persist_noclobber(&target)?;
    } else {
        file.persist(&target)?;
    }
    #[cfg(unix)]
    std::fs::File::open(dir)
        .and_then(|directory| directory.sync_all())
        .context("The hook file was updated, but syncing its directory failed.")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn codex_approval_matches_the_effective_command() {
        // Independent fixture for Codex 0.180, effective command "example".
        let state = toml::Value::try_from(serde_json::json!({
            "trusted_hash": "sha256:438bfbfd9790d07001232082b0922dd2bb60d060143b4e9af3548d41cddcb53f"
        })).unwrap();
        let mut handler = json!({"command": "example", "statusMessage": "Okena session recovery",
                                 "timeout": 5, "type": "command"});
        if cfg!(windows) {
            handler["commandWindows"] = handler["command"].take();
            handler["command"] = json!("ignored");
        }
        assert_eq!(
            codex_trust(Some(&state), handler.clone()),
            Status::Installed
        );
        handler[if cfg!(windows) {
            "commandWindows"
        } else {
            "command"
        }] = json!("changed");
        assert_eq!(codex_trust(Some(&state), handler), Status::Modified);
    }

    #[test]
    fn codex_approval_is_scoped_to_the_file_and_handler_index() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hooks.json");
        let config = dir.path().join("config.toml");
        let exe = dir.path().join("okena");
        let check = |edit| inspect(Agent::Codex, &path, &exe, edit);
        fs::write(&path, r#"{"hooks":{"SessionStart":[{"hooks":[]}]}}"#).unwrap();
        check(Some(&Status::Missing)).unwrap();
        let state = |index, entry| {
            format!(
                "[hooks.state.'{}:session_start:{index}:0']\n{entry}\n",
                path.display()
            )
        };
        fs::write(&config, state(0, "enabled = false")).unwrap();
        assert_eq!(check(None).unwrap(), Status::NeedsTrust);
        fs::write(&config, state(1, "trusted_hash = 'old'")).unwrap();
        assert_eq!(check(None).unwrap(), Status::Modified);
        let disabled = state(1, "enabled = false");
        fs::write(&config, &disabled).unwrap();
        assert!(check(Some(&Status::Modified)).is_err());
        let status = check(None).unwrap();
        assert_eq!(status, Status::Disabled { installed: true });
        check(Some(&status)).unwrap();
        assert_eq!(fs::read_to_string(config).unwrap(), disabled);
    }

    #[test]
    fn removing_codex_does_not_shift_other_approval_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hooks.json");
        let config = dir.path().join("config.toml");
        let exe = dir.path().join("okena");
        let own = Agent::Codex.group(&exe).unwrap();
        let other = json!({"hooks":[{"type":"command","command":"other"}]});
        let original = json!({"hooks":{"SessionStart":[own, other]}});
        fs::write(&path, original.to_string()).unwrap();
        let state = format!(
            "[hooks.state.'{}:session_start:0:0']\nenabled = false",
            path.display()
        );
        fs::write(&config, &state).unwrap();
        inspect(
            Agent::Codex,
            &path,
            &exe,
            Some(&Status::Disabled { installed: true }),
        )
        .unwrap();
        let edited: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(
            edited["hooks"]["SessionStart"],
            json!([{"hooks":[]}, other])
        );
        assert_eq!(fs::read_to_string(config).unwrap(), state);
    }

    #[test]
    fn install_and_remove_one_registration_without_touching_siblings() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("O'Kena $test & tools").join("okena.exe");
        for agent in [Agent::Codex, Agent::Claude] {
            let path = dir.path().join(agent.id());
            let sibling = r#"{"hooks":[{"type":"command","command":"other"}]}"#;
            let source = format!(
                r#"  {{"label":"\u0061","hooks":{{"Stop":[],"SessionStart":[{sibling}]}},"number":1.00}}"#
            );
            fs::write(&path, &source).unwrap();
            let check = |edit| inspect(agent, &path, &exe, edit);
            assert_eq!(check(None).unwrap(), Status::Missing);
            check(Some(&Status::Missing)).unwrap();
            let installed = fs::read_to_string(&path).unwrap();
            assert!(check(Some(&Status::Missing)).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), installed);
            let expected = if agent == Agent::Codex {
                Status::NeedsTrust
            } else {
                Status::Installed
            };
            assert_eq!(check(None).unwrap(), expected);
            let root: Value = serde_json::from_str(&installed).unwrap();
            let groups = root["hooks"]["SessionStart"].as_array().unwrap();
            assert_eq!(groups.len(), 2);
            let handler = &groups[1]["hooks"][0];
            assert_eq!(handler["statusMessage"], "Okena session recovery");
            let command = if cfg!(windows) && agent == Agent::Codex {
                &handler["commandWindows"]
            } else {
                &handler["command"]
            }
            .as_str()
            .unwrap();
            assert!(command.contains(&format!("agent report {}", agent.id())));
            assert!(command.contains("OKENA_TERMINAL_ID"));
            assert!(command.contains(if cfg!(windows) {
                "O''Kena"
            } else {
                "O'\\''Kena"
            }));
            check(Some(&expected)).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), source);
        }
    }

    #[test]
    fn missing_file_and_parent_sections_are_created_only_by_install() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("account/settings.json");
        let exe = std::env::current_exe().unwrap();
        for input in [
            None,
            Some("{}"),
            Some(r#"{"hooks":{}}"#),
            Some(r#"{"x":true,"hooks":{"Stop":[]}}"#),
        ] {
            if let Some(text) = input {
                fs::write(&path, text).unwrap()
            }
            assert_eq!(
                inspect(Agent::Claude, &path, &exe, None).unwrap(),
                Status::Missing
            );
            assert_eq!(read(&path).unwrap().as_deref(), input);
            inspect(Agent::Claude, &path, &exe, Some(&Status::Missing)).unwrap();
            assert_eq!(
                inspect(Agent::Claude, &path, &exe, None).unwrap(),
                Status::Installed
            );
        }
    }

    #[test]
    fn invalid_or_concurrently_modified_documents_are_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hooks.json");
        let exe = std::env::current_exe().unwrap();
        for input in [
            "",
            "[]",
            "{",
            r#"{"hooks":null}"#,
            r#"{"hooks":{},"hooks":{}}"#,
            r#"{"hooks":{"SessionStart":null}}"#,
            r#"{"hooks":{"SessionStart":[{}]}}"#,
        ] {
            fs::write(&path, input).unwrap();
            assert!(inspect(Agent::Codex, &path, &exe, Some(&Status::Missing)).is_err());
            assert_eq!(read(&path).unwrap().unwrap(), input);
        }
        assert!(persist(&path, Some("{}"), "new").is_err());
        assert!(persist(&path, None, "new").is_err());
    }

    #[test]
    fn external_hooks_plugin_and_disabled_settings_are_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let exe = std::env::current_exe().unwrap();
        for (agent, input, status) in [
            (
                Agent::Claude,
                r#"{"disableAllHooks":true}"#,
                Status::Disabled { installed: false },
            ),
            (
                Agent::Claude,
                r#"{"enabledPlugins":{"okena-lifecycle@okena":true}}"#,
                Status::Plugin,
            ),
            (
                Agent::Codex,
                include_str!("../../../integrations/codex/hooks.json"),
                Status::External,
            ),
            (
                Agent::Claude,
                include_str!("../../../integrations/claude-code/okena-lifecycle/hooks/hooks.json"),
                Status::External,
            ),
            (
                Agent::Claude,
                r#"{"hooks":{"SessionStart":[{"matcher":"resume","hooks":[{"type":"command","command":"okena agent report claude-code"}]}]}}"#,
                Status::Review,
            ),
        ] {
            fs::write(&path, input).unwrap();
            assert_eq!(inspect(agent, &path, &exe, None).unwrap(), status);
            assert!(inspect(agent, &path, &exe, Some(&status)).is_err());
            assert_eq!(read(&path).unwrap().unwrap(), input);
        }
    }

    #[test]
    fn codex_inline_registration_prevents_duplicate_json_install() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hooks.json");
        let exe = std::env::current_exe().unwrap();
        fs::write(
            dir.path().join("config.toml"),
            r#"
            [[hooks.SessionStart]]
            [[hooks.SessionStart.hooks]]
            type = "command"
            command = "okena agent report codex"
        "#,
        )
        .unwrap();
        assert_eq!(
            inspect(Agent::Codex, &path, &exe, None).unwrap(),
            Status::External
        );
        assert!(inspect(Agent::Codex, &path, &exe, Some(&Status::Missing)).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn preview_codex_hook_can_be_replaced_without_relaxing_ownership() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hooks.json");
        let old = dir.path().join("O'Kena preview").join("okena.exe");
        let exe = dir.path().join("okena.exe");
        let mut group = Agent::Codex.group(&old).unwrap();
        let handler = &mut group["hooks"][0];
        handler["command"] = json!(
            handler["command"]
                .as_str()
                .unwrap()
                .replace(" >/dev/null 2>&1 || true", "")
        );
        let write = |group: &Value| {
            let source = json!({"hooks":{"SessionStart":[group]}}).to_string();
            fs::write(&path, &source).unwrap();
            source
        };
        let inspect_as = |exe: &Path, edit| inspect(Agent::Codex, &path, exe, edit);
        write(&group);
        assert_eq!(inspect_as(&old, None).unwrap(), Status::NeedsTrust);
        let status = inspect_as(&exe, None).unwrap();
        assert_eq!(
            status,
            Status::OtherInstallation {
                registered: old,
                current: exe.clone(),
            }
        );
        assert!(!status.configured());
        inspect_as(&exe, Some(&status)).unwrap();
        assert_eq!(inspect_as(&exe, None).unwrap(), Status::NeedsTrust);
        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            saved["hooks"]["SessionStart"],
            json!([Agent::Codex.group(&exe).unwrap()])
        );

        // A different fallback command is not ours, even if commandWindows matches.
        group["hooks"][0]["command"] = json!("custom-okena agent report codex");
        let source = write(&group);
        let unverified = inspect_as(&exe, None).unwrap();
        assert_eq!(unverified, Status::External);
        assert!(!unverified.configured());
        for edit in [&status, &unverified] {
            assert!(inspect_as(&exe, Some(edit)).is_err());
        }
        assert_eq!(fs::read_to_string(path).unwrap(), source);
    }

    #[test]
    fn conflicting_installations_require_manual_review_in_either_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let exe = dir.path().join("okena");
        let mut groups = [
            Agent::Claude.group(&exe).unwrap(),
            Agent::Claude.group(&dir.path().join("old")).unwrap(),
        ];
        for _ in 0..2 {
            let source = json!({"hooks":{"SessionStart":groups}}).to_string();
            fs::write(&path, &source).unwrap();
            let check = |edit| inspect(Agent::Claude, &path, &exe, edit);
            assert_eq!(check(None).unwrap(), Status::Review);
            assert!(check(Some(&Status::Installed)).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), source);
            groups.reverse();
        }
    }

    #[test]
    fn replace_only_an_exact_registration_for_another_installation() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("O'Kena old").join("okena");
        let exe = dir.path().join("okena");
        for agent in [Agent::Codex, Agent::Claude] {
            let path = dir.path().join(agent.id());
            inspect(agent, &path, &old, Some(&Status::Missing)).unwrap();
            let moved = inspect(agent, &path, &exe, None).unwrap();
            assert_eq!(
                moved,
                Status::OtherInstallation {
                    registered: old.clone(),
                    current: exe.clone(),
                }
            );
            assert!(!moved.configured());
            inspect(agent, &path, &exe, Some(&moved)).unwrap();
            assert_eq!(
                inspect(agent, &path, &exe, None).unwrap(),
                if agent == Agent::Codex {
                    Status::NeedsTrust
                } else {
                    Status::Installed
                }
            );
            let mut custom = agent.group(&old).unwrap();
            custom["hooks"][0]["timeout"] = json!(9);
            let source = json!({"hooks":{"SessionStart":[custom]}}).to_string();
            fs::write(&path, &source).unwrap();
            assert!(inspect(agent, &path, &exe, Some(&moved)).is_err());
            assert_eq!(read(&path).unwrap().unwrap(), source);
        }
    }

    #[cfg(unix)]
    #[test]
    fn preserve_permissions_and_refuse_readonly_files() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, "{}").unwrap();
        let install = || {
            inspect(
                Agent::Claude,
                &path,
                Path::new("/usr/bin/okena"),
                Some(&Status::Missing),
            )
        };
        fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
        assert!(install().is_err());
        assert_eq!(read(&path).unwrap().unwrap(), "{}");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        install().unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }

    #[cfg(unix)]
    #[test]
    fn linked_dotfiles_are_edited_in_place_and_stay_linked() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let dotfiles = dir.path().join("dotfiles");
        let home = dir.path().join("home");
        fs::create_dir_all(&dotfiles).unwrap();
        fs::create_dir_all(&home).unwrap();
        let exe = Path::new("/usr/bin/okena");
        for (agent, name) in [
            (Agent::Codex, "hooks.json"),
            (Agent::Claude, "settings.json"),
        ] {
            let link = home.join(name);
            fs::write(dotfiles.join(name), r#"{"model":"x"}"#).unwrap();
            fs::write(dotfiles.join("config.toml"), "model = 'x'").unwrap();
            symlink(Path::new("../dotfiles").join(name), &link).unwrap();
            let _ = symlink("../dotfiles/config.toml", home.join("config.toml"));
            inspect(agent, &link, exe, Some(&Status::Missing)).unwrap();
            assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
            let text = fs::read_to_string(dotfiles.join(name)).unwrap();
            assert!(text.contains(r#""model":"x""#) && text.contains("agent report"));
            assert_eq!(
                inspect(agent, &link, exe, None).unwrap(),
                if agent == Agent::Codex {
                    Status::NeedsTrust
                } else {
                    Status::Installed
                }
            );
        }
        let broken = home.join("broken.json");
        symlink("missing.json", &broken).unwrap();
        assert!(inspect(Agent::Claude, &broken, exe, Some(&Status::Missing)).is_err());
        assert!(fs::symlink_metadata(&broken).unwrap().is_symlink());
        assert!(!home.join("missing.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_moved_or_failing_okena_never_disturbs_the_agent() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("O'Kena $(touch pwned) `id`");
        let run = |terminal: Option<&str>| {
            let group = Agent::Claude.group(&exe).unwrap();
            let mut sh = std::process::Command::new("sh");
            sh.args(["-c", group["hooks"][0]["command"].as_str().unwrap()])
                .current_dir(dir.path())
                .env_remove("OKENA_TERMINAL_ID")
                .stdin(std::process::Stdio::null());
            if let Some(id) = terminal {
                sh.env("OKENA_TERMINAL_ID", id);
            }
            let out = sh.output().unwrap();
            assert!(out.status.success(), "{out:?}");
            assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
        };
        let ran = dir.path().join("ran");
        run(Some("id"));
        fs::write(
            &exe,
            "#!/bin/sh\necho \"$@\" | tee ran\necho oops >&2\nexit 3\n",
        )
        .unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        run(None);
        assert!(!ran.exists());
        run(Some("'; touch pwned; '"));
        assert_eq!(
            fs::read_to_string(&ran).unwrap(),
            "agent report claude-code\n"
        );
        assert!(!dir.path().join("pwned").exists());
    }

    #[test]
    fn edits_keep_the_layout_of_a_formatted_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let exe = std::env::current_exe().unwrap();
        let edit = |status| inspect(Agent::Claude, &path, &exe, Some(&status)).unwrap();
        let one = r#"{ "hooks": [ { "type": "command", "command": "one" } ] }"#;
        let two = one.replace("one", "two");
        let source = format!(
            "{{\n  \"hooks\": {{\n    \"SessionStart\": [\n      {one},\n\n      {two}\n    ]\n  }}\n}}\n"
        );
        fs::write(&path, &source).unwrap();
        edit(Status::Missing);
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .starts_with(source.split_once("\n    ]").unwrap().0)
        );
        edit(Status::Installed);
        assert_eq!(fs::read_to_string(&path).unwrap(), source);

        // Our entry first: its separator goes with it, the rest stays.
        let own = Agent::Claude.group(&exe).unwrap();
        fs::write(
            &path,
            source.replacen(one, &format!("{own},\n      {one}"), 1),
        )
        .unwrap();
        edit(Status::Installed);
        assert_eq!(fs::read_to_string(&path).unwrap(), source);

        fs::write(&path, "{\n  \"n\": 1.00\n}\n").unwrap();
        edit(Status::Missing);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("{\n  \"n\": 1.00,\n  \"hooks\""), "{text}");
    }

    #[test]
    fn an_installed_hook_can_be_removed_while_hooks_are_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let exe = std::env::current_exe().unwrap();
        let own = Agent::Claude.group(&exe).unwrap();
        let source = json!({"disableAllHooks": true, "hooks": {"SessionStart": [own]}});
        fs::write(&path, source.to_string()).unwrap();
        let status = inspect(Agent::Claude, &path, &exe, None).unwrap();
        assert_eq!(status, Status::Disabled { installed: true });
        assert!(!status.configured());
        inspect(Agent::Claude, &path, &exe, Some(&status)).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            r#"{"disableAllHooks":true,"hooks":{"SessionStart":[]}}"#
        );
    }

    #[test]
    fn a_dialog_for_another_account_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hooks.json");
        let check = Check {
            agent: Agent::Codex,
            path: path.clone(),
            // Never editable, so a broken guard cannot reach the real file.
            status: Status::External,
        };
        let exe = std::env::current_exe().unwrap();
        let error = RecoveryHooks::apply(&AppSettings::default(), &exe, &check).unwrap_err();
        assert!(error.to_string().contains("path changed"), "{error}");
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn hard_links_are_refused_and_the_group_is_kept() {
        use std::os::unix::fs::{MetadataExt, chown};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let exe = Path::new("/usr/bin/okena");
        let install = || inspect(Agent::Claude, &path, exe, Some(&Status::Missing));
        fs::write(&path, "{}").unwrap();
        let copy = dir.path().join("copy.json");
        fs::hard_link(&path, &copy).unwrap();
        assert!(install().is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{}");
        fs::remove_file(&copy).unwrap();

        // SAFETY: the buffer holds as many ids as the call is told.
        let mut groups = [0; 256];
        let count = unsafe { libc::getgroups(256, groups.as_mut_ptr()) };
        let current = fs::metadata(&path).unwrap().gid();
        let other = groups
            .into_iter()
            .take(usize::try_from(count).unwrap_or(0))
            .find(|gid| *gid != current && chown(&path, None, Some(*gid)).is_ok());
        install().unwrap();
        assert_eq!(fs::metadata(&path).unwrap().gid(), other.unwrap_or(current));
    }

    #[test]
    fn disabling_recovery_hides_stale_sessions_and_warnings_across_panes() {
        use okena_core::api::ApiAgentAttachment;
        let mut remote = RemoteSyncState::new();
        let saved = ApiAgentAttachment {
            agent: "codex".into(),
            session_id: "12345678-9abc-4def-8901-234567890abc".into(),
        };
        assert!(!remote.has_recovery_snapshot());
        remote
            .agent_recovery
            .insert("local-daemon".into(), Default::default());
        assert!(remote.has_recovery_snapshot());
        remote
            .agent_recovery
            .get_mut("local-daemon")
            .unwrap()
            .insert("a".into(), saved.clone());
        let mut hooks = RecoveryHooks {
            enabled: true,
            checks: vec![Check {
                agent: Agent::Codex,
                path: PathBuf::new(),
                status: Status::Missing,
            }],
            ..Default::default()
        };
        let a = "remote:local-daemon:a";
        let b = "remote:local-daemon:b";
        assert_eq!(
            hooks.for_terminal(&remote, a).0,
            AgentRecovery::Attached(&saved)
        );
        assert_eq!(hooks.for_terminal(&remote, b).0, AgentRecovery::Missing);
        assert_eq!(hooks.for_terminal(&remote, b).1.len(), 1);
        assert!(hooks.for_terminal(&remote, "remote:other:id").1.is_empty());
        hooks.enabled = false;
        for id in [a, b] {
            let (recovery, checks) = hooks.for_terminal(&remote, id);
            assert_eq!(recovery, AgentRecovery::Unavailable);
            assert!(checks.is_empty());
        }
        hooks.enabled = true;
        assert_eq!(
            hooks.for_terminal(&remote, a).0,
            AgentRecovery::Attached(&saved)
        );
    }
}
