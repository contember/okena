use okena_core::shell::ShellType;

use super::StartPageButton;

impl StartPageButton {
    /// The shell and optional shell command a click on this button launches.
    pub fn launch(&self) -> Result<(ShellType, Option<String>), &'static str> {
        if self.run_directly {
            return Ok((parse_direct_command(&self.command)?, None));
        }
        Ok((
            self.shell.clone().unwrap_or_default(),
            Some(self.command.clone()),
        ))
    }
}

/// Parse the command into the executable and its literal arguments without using a shell.
pub fn parse_direct_command(command: &str) -> Result<ShellType, &'static str> {
    if command.contains('\0') {
        return Err("The command contains a null character.");
    }
    let mut args =
        split_command_line(command.trim_matches(|ch: char| ch.is_ascii_whitespace()))?.into_iter();
    let path = args
        .next()
        .filter(|path| !path.trim().is_empty())
        .ok_or("Enter an executable name or path.")?;
    Ok(ShellType::Program {
        path,
        args: args.collect(),
    })
}

fn split_command_line(command: &str) -> Result<Vec<String>, &'static str> {
    let mut args = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    let mut started = false;
    let mut backslashes = 0;
    let mut chars = command.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '\\' {
            backslashes += 1;
            continue;
        }
        if ch == '"' {
            // Only a quote gives the preceding backslashes special meaning.
            word.extend(std::iter::repeat_n('\\', backslashes / 2));
            if !backslashes.is_multiple_of(2) || (quoted && chars.next_if_eq(&'"').is_some()) {
                word.push('"');
            } else {
                quoted = !quoted;
            }
            started = true;
        } else {
            word.extend(std::iter::repeat_n('\\', backslashes));
            if ch.is_ascii_whitespace() && !quoted {
                if started || !word.is_empty() {
                    args.push(std::mem::take(&mut word));
                    started = false;
                }
            } else {
                word.push(ch);
            }
        }
        backslashes = 0;
    }
    if quoted {
        return Err("Close all double quotes. Double any trailing backslash inside quotes.");
    }
    word.extend(std::iter::repeat_n('\\', backslashes));
    if started || !word.is_empty() {
        args.push(word);
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_page_legacy_command_switches_modes_without_rewriting() {
        let mut button: StartPageButton = serde_json::from_value(serde_json::json!({
            "name": "Codex", "command": "codex --no-daemon \"two words\" \"\""
        }))
        .unwrap();
        let text = button.command.clone();
        let shell = ShellType::Custom {
            path: "pwsh".into(),
            args: vec!["-NoLogo".into()],
        };
        button.shell = Some(shell.clone());
        let shell_launch = button.launch().unwrap();
        assert_eq!(shell_launch, (shell, Some(text.clone())));
        button.run_directly = true;
        assert_eq!(
            button.launch().unwrap(),
            (
                ShellType::Program {
                    path: "codex".into(),
                    args: vec!["--no-daemon".into(), "two words".into(), String::new()],
                },
                None,
            )
        );
        assert_eq!(button.command, text);
        button.run_directly = false;
        assert_eq!(button.launch().unwrap(), shell_launch);
    }

    #[test]
    fn start_page_buttons_without_run_directly_load_and_save_unchanged() {
        let saved = serde_json::json!([
            {"name": "Git", "command": "git status", "shell": null},
            {
                "name": "Login shell",
                "command": "htop",
                "shell": {"type": "Custom", "path": "/bin/bash", "args": ["-l"]},
                "shortcut": "ctrl-alt-shift-x"
            }
        ]);
        let buttons: Vec<StartPageButton> = serde_json::from_value(saved.clone()).unwrap();
        assert!(buttons.iter().all(|button| !button.run_directly));
        assert_eq!(serde_json::to_value(&buttons).unwrap(), saved);
        assert_eq!(
            buttons[0].launch().unwrap(),
            (ShellType::Default, Some("git status".into()))
        );
    }

    #[test]
    fn start_page_direct_button_round_trips_through_settings_json() {
        let button = StartPageButton {
            name: "Codex".into(),
            command: r#""C:\Program Files\Codex\codex.exe" --no-daemon"#.into(),
            run_directly: true,
            ..Default::default()
        };
        let saved = serde_json::to_value(&button).unwrap();
        assert_eq!(saved["run_directly"], true);
        let loaded: StartPageButton = serde_json::from_value(saved).unwrap();
        assert_eq!(loaded, button);
        assert_eq!(
            loaded.launch().unwrap(),
            (
                ShellType::Program {
                    path: r"C:\Program Files\Codex\codex.exe".into(),
                    args: vec!["--no-daemon".into()],
                },
                None,
            )
        );
    }

    #[test]
    fn start_page_invalid_direct_command_returns_an_editor_error() {
        for command in ["", "\"\" argument", "codex \"open quote", "codex\0ignored"] {
            assert!(parse_direct_command(command).is_err(), "{command:?}");
        }
    }

    #[test]
    fn start_page_splits_and_trims_only_on_ascii_whitespace() {
        assert_eq!(
            parse_direct_command(" \tcodex\u{a0}x --flag\n").unwrap(),
            ShellType::Program {
                path: "codex\u{a0}x".into(),
                args: vec!["--flag".into()],
            }
        );
        assert_eq!(
            parse_direct_command("\u{a0}codex").unwrap(),
            ShellType::Program {
                path: "\u{a0}codex".into(),
                args: Vec::new(),
            }
        );
    }

    #[test]
    fn start_page_parses_the_same_double_quote_syntax_on_every_host() {
        assert_eq!(
            parse_direct_command(r#"codex "a""b" "" "my file" 'literal'"#).unwrap(),
            ShellType::Program {
                path: "codex".into(),
                args: vec![
                    "a\"b".into(),
                    String::new(),
                    "my file".into(),
                    "'literal'".into()
                ],
            }
        );
        assert!(parse_direct_command(r#"codex "C:\two words\""#).is_err());
    }

    #[test]
    fn start_page_keeps_paths_backslashes_and_hash_arguments_verbatim() {
        assert_eq!(
            parse_direct_command(
                r#""\\server\tools with spaces\codex.exe" C:\work\repo "C:\two words\\\\" #tag"#
            )
            .unwrap(),
            ShellType::Program {
                path: r"\\server\tools with spaces\codex.exe".into(),
                args: vec![
                    r"C:\work\repo".into(),
                    r"C:\two words\\".into(),
                    "#tag".into()
                ],
            }
        );
    }
}
