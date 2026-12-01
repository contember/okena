use std::borrow::Cow;

use okena_core::shell::ShellType;

use super::StartPageButton;

impl StartPageButton {
    pub fn is_direct(&self) -> bool {
        self.run_directly || matches!(self.shell, Some(ShellType::Program { .. }))
    }

    pub fn command_line(&self) -> Cow<'_, str> {
        // The first preview stored structured arguments in the button's shell.
        if let Some(ShellType::Program { path, args }) = &self.shell
            && !self.run_directly
        {
            return Cow::Owned(format_command_line(path, args));
        }
        Cow::Borrowed(&self.command)
    }

    pub fn launch(&self) -> Result<(ShellType, Option<String>), &'static str> {
        if self.run_directly {
            return Ok((parse_direct_command(&self.command)?, None));
        }
        let shell = self.shell.clone().unwrap_or_default();
        let command = (!matches!(shell, ShellType::Program { .. })).then(|| self.command.clone());
        Ok((shell, command))
    }
}

/// Parse the command into the executable and its literal arguments without using a shell.
pub fn parse_direct_command(command: &str) -> Result<ShellType, &'static str> {
    if command.contains('\0') {
        return Err("The command contains a null character.");
    }
    let mut args = split_command_line(command.trim())?.into_iter();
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

fn format_command_line(path: &str, args: &[String]) -> String {
    std::iter::once(path)
        .chain(args.iter().map(String::as_str))
        .map(quote_command_arg)
        .collect::<Vec<_>>()
        .join(" ")
}

fn quote_command_arg(arg: &str) -> Cow<'_, str> {
    if !arg.is_empty() && !arg.chars().any(|ch| ch.is_whitespace() || ch == '"') {
        return Cow::Borrowed(arg);
    }
    let mut quoted = String::from("\"");
    let mut backslashes = 0;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
            continue;
        }
        let escapes = if ch == '"' {
            2 * backslashes + 1
        } else {
            backslashes
        };
        quoted.extend(std::iter::repeat_n('\\', escapes));
        quoted.push(ch);
        backslashes = 0;
    }
    quoted.extend(std::iter::repeat_n('\\', 2 * backslashes));
    quoted.push('"');
    Cow::Owned(quoted)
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
        assert_eq!(button.command_line(), text);
        button.run_directly = false;
        assert_eq!(button.launch().unwrap(), shell_launch);
    }

    #[test]
    fn start_page_invalid_direct_command_returns_an_editor_error() {
        for command in ["", "\"\" argument", "codex \"open quote", "codex\0ignored"] {
            assert!(parse_direct_command(command).is_err(), "{command:?}");
        }
    }

    #[test]
    fn start_page_preview_arguments_round_trip_through_one_line() {
        let legacy = StartPageButton {
            shell: Some(ShellType::Program {
                path: "tools with spaces/codex".into(),
                args: vec![
                    "--no-daemon".into(),
                    "two words\\".into(),
                    "\"quoted\"".into(),
                    String::new(),
                ],
            }),
            ..Default::default()
        };
        let command = legacy.command_line();
        assert!(legacy.is_direct());
        assert_eq!(
            parse_direct_command(&command).unwrap(),
            legacy.launch().unwrap().0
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
