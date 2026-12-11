//! Exercise startup before any profile resolution or GUI construction.
use std::process::{Command, Output};

/// Runs the binary over a scratch config, runtime and home: should a gate
/// regress, the process must not reach the user's profile, daemon or dtach pool.
fn cli(args: &[&str]) -> Output {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after the epoch")
        .as_nanos();
    let root =
        std::env::temp_dir().join(format!("okena-cli-startup-{}-{unique}", std::process::id()));
    for sub in ["cfg", "run", "home"] {
        std::fs::create_dir_all(root.join(sub)).expect("scratch directory");
    }
    let output = Command::new(env!("CARGO_BIN_EXE_okena"))
        .args(args)
        .env("XDG_CONFIG_HOME", root.join("cfg"))
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env("HOME", root.join("home"))
        .env_remove("OKENA_PROFILE")
        .env_remove("OKENA_TERMINAL_ID")
        .output()
        .expect("run the shipped binary");
    let _ = std::fs::remove_dir_all(&root);
    output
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
    for args in [&["--version"][..], &["-V"]] {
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
