//! An environment variable for a launch, carried in its argv.
//!
//! A launch okena stores is a program and its arguments (`ShellType::Custom`),
//! and every route that starts or restarts it reads that argv. Some agents
//! take part of their configuration only from the environment — OpenCode reads
//! extra config from `OPENCODE_CONFIG` / `OPENCODE_CONFIG_CONTENT` and has no
//! flag for it. So a launch can carry `@okena-env:NAME=VALUE` among its
//! arguments: the stored launch keeps its shape, and the terminal layer takes
//! these arguments out of argv and sets them on the process when it spawns
//! (`okena_terminal::brief_file::resolve_plan`).
//!
//! Like the brief reference, the value is not secret: it is stored with the
//! launch in `workspace.json`.

/// What marks an argument as an environment variable for the launch.
pub const PREFIX: &str = "@okena-env:";

/// The argument that sets `name` to `value` for a launch.
pub fn arg(name: &str, value: &str) -> String {
    format!("{PREFIX}{name}={value}")
}

/// The variable `arg` sets, if it is an environment argument with a valid
/// name (`[A-Za-z_][A-Za-z0-9_]*`). Anything else is an ordinary argument.
pub fn parse(arg: &str) -> Option<(&str, &str)> {
    let (name, value) = arg.strip_prefix(PREFIX)?.split_once('=')?;
    is_valid_name(name).then_some((name, value))
}

fn is_valid_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// `args` without their environment arguments, and the variables those set in
/// order (a later one for the same name wins when applied).
pub fn split(args: &[String]) -> (Vec<String>, Vec<(String, String)>) {
    let mut rest = Vec::with_capacity(args.len());
    let mut env = Vec::new();
    for a in args {
        match parse(a) {
            Some((name, value)) => env.push((name.to_string(), value.to_string())),
            None => rest.push(a.clone()),
        }
    }
    (rest, env)
}

/// The value `args` set for `name`, the last one when set twice.
pub fn value_of<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .filter_map(|a| parse(a))
        .filter(|(n, _)| *n == name)
        .map(|(_, v)| v)
        .next_back()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn an_env_argument_round_trips() {
        let a = arg("OPENCODE_CONFIG_CONTENT", r#"{"model":"a/b"}"#);
        assert_eq!(
            parse(&a),
            Some(("OPENCODE_CONFIG_CONTENT", r#"{"model":"a/b"}"#))
        );
        // A value may itself hold `=`.
        assert_eq!(parse(&arg("X", "a=b")), Some(("X", "a=b")));
        assert_eq!(parse(&arg("X", "")), Some(("X", "")));
    }

    #[test]
    fn only_a_valid_name_makes_an_env_argument() {
        for bad in [
            "@okena-env:",
            "@okena-env:=x",
            "@okena-env:1X=x",
            "@okena-env:A B=x",
            "@okena-env:A;B=x",
            "@okena-env:NOEQUALS",
            "okena-env:A=x",
            "--prompt",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn split_keeps_every_other_argument_in_order() {
        let args = strings(&[
            "--standalone",
            &arg("A", "1"),
            "--prompt",
            "hi",
            &arg("B", "2"),
        ]);
        let (rest, env) = split(&args);
        assert_eq!(rest, strings(&["--standalone", "--prompt", "hi"]));
        assert_eq!(
            env,
            [("A".to_string(), "1".to_string()), ("B".to_string(), "2".to_string())]
        );
        assert_eq!(value_of(&args, "B"), Some("2"));
        assert_eq!(value_of(&args, "C"), None);
    }
}
