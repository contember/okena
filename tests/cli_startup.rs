//! Exercise startup before any profile resolution or GUI construction.
use std::process::{Command, Output};

fn cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_okena"))
        .args(args)
        .env_remove("OKENA_TERMINAL_ID")
        .output()
        .expect("run the shipped binary")
}

#[test]
fn a_forwarded_version_flag_does_not_bypass_cli_validation() {
    let output = cli(&[
        "--invalid-startup-option",
        "value",
        "run",
        "t1",
        "node",
        "--version",
    ]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("--invalid-startup-option"));
}

#[test]
fn version_and_help_exit_without_starting_the_app() {
    for args in [&["--version"][..], &["-V"], &["ls", "--version"]] {
        let output = cli(args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).starts_with("okena "));
    }
    for args in [
        &["--help"][..],
        &["--profile", "missing-startup-test-profile", "--help"],
        &[
            "--profile=missing-startup-test-profile",
            "term",
            "focus",
            "--help",
        ],
        &[
            "--headless",
            "--ui-owned",
            "--listen",
            "127.0.0.1",
            "--help",
        ],
    ] {
        let output = cli(args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("Usage:"));
    }
}
