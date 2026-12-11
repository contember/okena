//! Shared boundary between application startup and a CLI command's payload.
use crate::{CLAUDE_REMOTE_SUBCOMMAND, is_subcommand};

/// Application options and the untouched CLI tail from one argument walk.
/// Profile options belong to startup only before a CLI command. GUI launches
/// keep accepting them after a path, as profile-pinned relaunches append them.
#[derive(Debug, Default)]
pub struct StartupArgs {
    pub profile: Option<String>,
    pub new_profile: Option<String>,
    pub list_profiles: bool,
    pub version: bool,
    pub(crate) cli_args: Option<Vec<String>>,
    claude_remote: bool,
}

impl StartupArgs {
    /// Parse argv including the executable name. Unknown flags do not select
    /// CLI mode: an older binary may receive newer daemon/relaunch options.
    pub fn parse(args: &[String]) -> Self {
        let mut startup = Self::default();
        let mut clap_args = vec![args.first().cloned().unwrap_or_else(|| "okena".into())];
        let mut after_unknown_flag = false;
        let mut gui_path = false;
        let mut rest = args.iter().skip(1);
        while let Some(arg) = rest.next() {
            if arg.is_empty() || arg.starts_with("-psn_") {
                after_unknown_flag = false;
                continue;
            }
            if let Some(takes_value) = gui_flag(arg) {
                let value = if takes_value {
                    rest.next().cloned()
                } else {
                    None
                };
                match arg.as_str() {
                    "--profile" if startup.profile.is_none() => startup.profile = value,
                    "--new-profile" if startup.new_profile.is_none() => startup.new_profile = value,
                    "--list-profiles" => startup.list_profiles = true,
                    _ => {
                        if let Some(id) = arg.strip_prefix("--profile=")
                            && startup.profile.is_none()
                        {
                            startup.profile = Some(id.into());
                        }
                    }
                }
                after_unknown_flag = false;
                continue;
            }
            if arg == "--version" {
                startup.version = true;
            }
            if gui_path {
                continue;
            }
            let help = matches!(arg.as_str(), "-h" | "--help" | "-V" | "--version");
            if !help && arg.starts_with('-') {
                clap_args.push(arg.clone());
                after_unknown_flag = !arg.contains('=');
                continue;
            }
            if !help && after_unknown_flag {
                clap_args.push(arg.clone());
                after_unknown_flag = false;
                continue;
            }
            if !help && looks_like_path(arg) {
                gui_path = true;
                continue;
            }
            clap_args.push(arg.clone());
            clap_args.extend(rest.cloned());
            startup.claude_remote = arg == CLAUDE_REMOTE_SUBCOMMAND;
            startup.cli_args = Some(clap_args);
            return startup;
        }
        startup
    }

    pub fn is_cli_invocation(&self) -> bool {
        self.cli_args.is_some()
    }

    pub fn is_claude_remote(&self) -> bool {
        self.claude_remote
    }
}

/// The GUI's own flags and whether they consume a separate value. Only
/// `--profile` also accepts `--flag=value`, matching the startup contract.
const GUI_FLAGS: &[(&str, bool)] = &[
    ("--profile", true),
    ("--new-profile", true),
    ("--list-profiles", false),
    ("--headless", false),
    (okena_remote_server::local::UI_OWNED_FLAG, false),
    ("--listen", true),
    ("--remote", false),
    (okena_remote_server::local::AWAIT_PID_FLAG, true),
    (
        okena_remote_server::local::COMPLETE_CONFIG_RESTORE_FLAG,
        false,
    ),
    (okena_remote_server::local::REVERT_TARGET_EXE_FLAG, true),
];

fn gui_flag(arg: &str) -> Option<bool> {
    if let Some((name, _)) = arg.split_once('=') {
        return (name == "--profile").then_some(false);
    }
    GUI_FLAGS
        .iter()
        .find(|(name, _)| *name == arg)
        .map(|&(_, takes_value)| takes_value)
}

fn looks_like_path(arg: &str) -> bool {
    arg.contains('/')
        || arg.contains('\\')
        || arg == "."
        || arg == ".."
        || (arg.len() == 2 && arg.ends_with(':') && arg.as_bytes()[0].is_ascii_alphabetic())
        || (!is_subcommand(arg) && std::path::Path::new(arg).exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> StartupArgs {
        StartupArgs::parse(
            &std::iter::once("okena")
                .chain(args.iter().copied())
                .map(str::to_string)
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn cli_payload_never_selects_application_options() {
        for prefix in [
            vec!["run", "t1", "tool"],
            vec!["send", "t1"],
            vec!["claude", "prompt", "t1"],
            vec!["claude", "start", "t1", "--"],
        ] {
            let mut args = prefix.clone();
            args.extend([
                "--profile",
                "other",
                "--new-profile",
                "other",
                "--list-profiles",
                "--version",
                "--ui-owned",
                "--headless",
            ]);
            let startup = parse(&args);
            assert!(startup.is_cli_invocation(), "{args:?}");
            assert_eq!(startup.profile, None, "{args:?}");
            assert_eq!(startup.new_profile, None, "{args:?}");
            assert!(!startup.list_profiles && !startup.version, "{args:?}");
            assert_eq!(startup.cli_args.unwrap()[1..], args, "{prefix:?}");
        }
    }

    #[test]
    fn gui_relaunches_keep_profile_flags_after_the_path() {
        for path in [".", "..", "C:\\projects\\site", "/home/u/site"] {
            for args in [
                vec!["--profile", "work", path],
                vec![path, "--profile", "work"],
                vec![path, "--profile=work"],
            ] {
                let startup = parse(&args);
                assert!(!startup.is_cli_invocation(), "{args:?}");
                assert_eq!(startup.profile.as_deref(), Some("work"), "{args:?}");
            }
        }
    }

    #[test]
    fn option_values_are_not_reinterpreted_as_options() {
        let startup = parse(&["--profile", "--version", "ls"]);
        assert_eq!(startup.profile.as_deref(), Some("--version"));
        assert!(!startup.version);
        let startup = parse(&["--new-profile", "--list-profiles", "skill", "show"]);
        assert_eq!(startup.new_profile.as_deref(), Some("--list-profiles"));
        assert!(!startup.list_profiles);
    }

    #[test]
    fn leading_options_and_prefixed_hooks_share_the_boundary() {
        let startup = parse(&["--profile=work", "run", "t1", "tool", "--profile", "other"]);
        assert_eq!(startup.profile.as_deref(), Some("work"));
        for args in [
            vec!["claude-remote", "channel"],
            vec!["--profile", "work", "claude-remote", "channel"],
            vec![
                "--window",
                "main",
                "--profile",
                "work",
                "claude-remote",
                "channel",
            ],
            vec!["--window=main", "claude-remote", "channel"],
        ] {
            assert!(parse(&args).is_claude_remote(), "{args:?}");
        }
        assert!(!parse(&["run", "t1", "claude-remote"]).is_claude_remote());
    }
}
