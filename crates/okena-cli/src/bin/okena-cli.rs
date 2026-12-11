//! GPUI-free `okena` CLI for headless hosts (a server, a container) that run
//! `okena-daemon` without the desktop app. Same subcommands as the desktop
//! binary, but it never launches a GUI. Install it as `okena` next to
//! `okena-daemon`: the daemon runs that sibling for Claude Remote's hooks and
//! channel.
//!
//! The profile is resolved like `src/main.rs` does for a subcommand, minus the
//! desktop's start-up bookkeeping (legacy migration, config snapshots), which
//! the daemon does itself.
use okena_core::profiles;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let startup = okena_cli::StartupArgs::parse(&args);
    if let Some(code) = okena_cli::agent::try_handle_report(&startup) {
        std::process::exit(code);
    }
    if let Some(code) = startup.reject_unparsable_args() {
        std::process::exit(code);
    }
    if startup.list_profiles {
        profiles::list_profiles();
        return;
    }
    let new_profile = startup.new_profile.clone();
    let is_cli = startup.is_cli_invocation();
    // Where the desktop binary would open a window: say so before the profile
    // is touched, so a bare `okena` writes nothing.
    if !is_cli && new_profile.is_none() {
        eprintln!(
            "okena: this build has no GUI; run `okena-daemon` and use a subcommand (`okena --help`)"
        );
        std::process::exit(2);
    }

    let hook = startup.is_claude_remote();
    let profile_flag = match new_profile {
        Some(name) if !hook => match profiles::create_profile(&name) {
            Ok(id) => {
                eprintln!("Created profile '{name}' (id: {id})");
                if !is_cli {
                    return;
                }
                Some(id)
            }
            Err(e) => {
                eprintln!("Failed to create profile: {e}");
                std::process::exit(1);
            }
        },
        _ => startup.profile.clone(),
    };
    // `claude-remote` runs as a Claude Code hook, often several at once:
    // resolve the profile read-only and never fail Claude (as `src/main.rs`).
    let paths = if hook {
        profiles::resolve_existing_profile(profile_flag)
    } else {
        profiles::resolve_active_profile(profile_flag)
    };
    let paths = match paths {
        Ok(paths) => paths,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(if hook { 0 } else { 1 });
        }
    };
    if !hook {
        // SAFETY: no threads have been spawned yet.
        unsafe { std::env::set_var("OKENA_PROFILE", &paths.id) };
    }
    profiles::init_profile(paths);
    // A CLI invocation always yields an exit code; `claude-remote` must exit 0.
    std::process::exit(startup.try_handle_cli().unwrap_or(0));
}
