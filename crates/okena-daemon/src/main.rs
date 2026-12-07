//! Standalone, GPUI-free headless daemon binary.
//!
//! This is the runnable counterpart of `okena --headless`: it boots the headless
//! server by constructing and running [`okena_daemon_core::DaemonCore`], with no
//! GPUI anywhere in scope. It mirrors the GUI's `run_headless` bootstrap
//! (`src/main.rs`), but loads settings via the gpui-free
//! [`okena_workspace::settings::load_settings`] instead of GPUI's
//! `settings::init_settings(cx)`.
//!
//! The desktop uses `okena --headless` for its UI-owned daemon. This dedicated
//! binary is used only when started explicitly and runs the same `DaemonCore`.

use std::io::Write;
use std::net::IpAddr;

use anyhow::Context;
use okena_daemon_core::{DaemonCore, DaemonParams};
use okena_workspace::persistence;
use okena_workspace::settings::load_settings;

/// Writes to both stderr and a log file simultaneously (mirrors the GUI's
/// `TeeWriter`). The daemon is spawned by the GUI with inherited stdio, so its
/// stderr lands in the GUI's terminal; teeing to a dedicated `okena-daemon.log`
/// keeps a durable record (incl. panics) separate from the GUI's `okena.log`.
struct TeeWriter {
    stderr: std::io::Stderr,
    file: std::fs::File,
}

impl Write for TeeWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _ = self.stderr.write_all(buf);
        self.file.write_all(buf)?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        let _ = self.stderr.flush();
        self.file.flush()
    }
}

fn main() -> anyhow::Result<()> {
    okena_remote_server::local::remember_current_executable()
        .context("failed to remember daemon executable path")?;

    if std::env::args().any(|a| a == "--version") {
        println!(
            "okena-daemon {}",
            okena_core::build_info::BUILD_INFO.version
        );
        return Ok(());
    }

    // `--ai-proxy <profile-root>`: the per-profile AI proxy the daemon starts.
    // Gated before profile resolution and logging; it has its own of both.
    if let Some(profile_root) = okena_ai::proxy_args(&std::env::args().collect::<Vec<_>>()) {
        if let Err(error) = okena_ai::run(profile_root) {
            eprintln!("AI proxy failed: {error:#}");
            std::process::exit(1);
        }
        return Ok(());
    }

    // 0. Resolve the active profile (env-only: the spawning desktop propagates
    //    OKENA_PROFILE; a standalone daemon reads the default / last-used). This
    //    makes get_config_dir() resolve the SAME profile dir the desktop uses, so
    //    both read/write the same workspace. Must run before logging (which uses
    //    the profile's paths) and before load_settings()/load_workspace().
    let profile_paths = match okena_core::profiles::resolve_active_profile(None) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    // SAFETY: called before any threads are spawned; no concurrent env access.
    unsafe { std::env::set_var("OKENA_PROFILE", &profile_paths.id) };
    // Capture the daemon log path BEFORE moving `profile_paths` into the global.
    let daemon_log = profile_paths.root.join("okena-daemon.log");
    okena_core::profiles::init_profile(profile_paths);
    if let Err(e) =
        okena_core::profiles::migrate_legacy_layout_if_needed(okena_core::profiles::current())
    {
        eprintln!("Warning: profile migration failed: {e}");
    }

    // Snapshot the existing config BEFORE load_settings()/load_workspace() so an
    // upgrade can be reverted to an old-format config the previous binary reads.
    // Shares the marker + config-backups dir with the GUI (first-wins, idempotent).
    {
        use okena_core::profiles::SchemaVersion;
        use okena_workspace::persistence::{
            SETTINGS_VERSION, WINDOW_LAYOUT_VERSION, WORKSPACE_VERSION,
        };
        let schema_versions = [
            SchemaVersion {
                file: "workspace.json",
                current: WORKSPACE_VERSION,
            },
            SchemaVersion {
                file: "settings.json",
                current: SETTINGS_VERSION,
            },
            SchemaVersion {
                file: "window-layout.json",
                current: WINDOW_LAYOUT_VERSION,
            },
        ];
        if let Err(e) = okena_core::profiles::snapshot_configs_before_upgrade(
            okena_core::profiles::current(),
            env!("CARGO_PKG_VERSION"),
            &schema_versions,
        ) {
            eprintln!("Warning: config snapshot failed: {e}");
        }
        okena_core::profiles::record_app_version(
            okena_core::profiles::current(),
            env!("CARGO_PKG_VERSION"),
        );
    }

    // 1. Logging: env_logger driven by RUST_LOG (default "info"), teed to
    //    `okena-daemon.log` so the daemon's output + panics survive even though
    //    its stderr is the GUI's inherited terminal. Best-effort: if the file
    //    can't be opened we fall back to plain stderr.
    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    if let Ok(file) = std::fs::File::create(&daemon_log) {
        builder.target(env_logger::fmt::Target::Pipe(Box::new(TeeWriter {
            stderr: std::io::stderr(),
            file,
        })));
    }
    builder.init();

    // Log panics (with a backtrace) to okena-daemon.log. Without this a panic on
    // the awaited path (command loop / startup) aborts the process leaving only
    // the client's "connection refused" — no cause. The default hook still runs
    // after, preserving normal stderr output.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        log::error!("daemon PANIC: {info}\n{backtrace}");
        default_hook(info);
    }));

    // 1b. Self-restart handoff: a daemon restarting itself spawns this process
    //     with `--await-pid <old_pid>` (see okena_remote_server::routes::restart).
    //     Wait for the outgoing daemon to exit BEFORE constructing DaemonCore,
    //     which acquires the instance lock (fail-fast against a live PID) and
    //     binds a port (the old one may linger in TIME_WAIT). Bounded so a wedged
    //     predecessor doesn't hang the new daemon forever; on timeout we proceed
    //     anyway and let the lock acquisition surface the real error.
    if let Some(old_pid) = okena_remote_server::local::parse_await_pid(std::env::args()) {
        log::info!("restart: waiting for outgoing daemon (pid {old_pid}) to exit");
        let exited = okena_remote_server::local::wait_for_pid_exit(
            old_pid,
            std::time::Duration::from_secs(10),
        );
        if !exited {
            log::warn!(
                "restart: outgoing daemon (pid {old_pid}) still alive after 10s; \
                 proceeding (lock acquisition will fail if it truly holds the lock)"
            );
        }
    }

    if okena_remote_server::local::complete_config_restore_if_requested()? {
        return Ok(());
    }
    // 1c. Install the agent-harness registry (resume argv per agent id) before
    //     anything can reach a restore path. This binary owns restore just as
    //     much as the GUI does, so without it `for_agent()` misses and
    //     auto-resume silently does nothing here.
    okena_agent_harnesses::install();

    // 2. Optional `--listen <ip>` override. Parsing is intentionally minimal and
    //    dependency-free; the error messages mirror the GUI's `src/main.rs`.
    let listen_override: Option<IpAddr> = parse_listen_override();

    // 3. Load settings (gpui-free), then the workspace — falling back to the
    //    default workspace on error, logging like the GUI's `run_headless`.
    let settings = load_settings();
    let session_backend = settings.session_backend; // `Copy`
    let loaded_workspace = persistence::load_workspace_with_cleanup_for_shell(
        session_backend,
        &settings.default_shell,
    ).unwrap_or_else(|e| {
        log::error!(
            "Failed to load workspace: {}. A backup may have been saved to {:?}. Using default workspace.",
            e,
            persistence::get_workspace_path().with_extension("json.bak")
        );
        persistence::LoadedWorkspace {
            data: persistence::default_workspace(),
            stale_terminal_ids: Vec::new(),
            removed_worktrees: Vec::new(),
        }
    });

    // 4. Resolve TCP bind addresses. Same-host access is always available via
    // loopback (and Unix socket on Unix). When the user enables remote server
    // mode, also bind the configured interface so off-host clients can connect.
    // An explicit `--listen` is standalone/headless intent and is honored even
    // when the settings toggle is off.
    let listen_addrs =
        okena_remote_server::local::resolve_daemon_listen_addrs(listen_override, &settings);

    // 5. Build params (read TLS out before moving `settings`) and run. `run`
    //    blocks until the bridge closes or ctrl-c arrives — that is expected,
    //    the daemon is UI-owned.
    //
    // TLS policy by deployment mode (architecture §1): a purely local daemon
    // serves plain http; once any non-loopback listener is active, honor the
    // user's TLS preference for off-host clients. Purely local daemons remain
    // plain HTTP and can also use the local Unix socket.
    let tls_enabled =
        listen_addrs.iter().any(|addr| !addr.is_loopback()) && settings.remote_tls_enabled;
    let params = DaemonParams {
        workspace_data: loaded_workspace.data,
        stale_terminal_ids: loaded_workspace.stale_terminal_ids,
        removed_worktrees: loaded_workspace.removed_worktrees,
        settings,
        session_backend,
        listen_addrs,
        tls_enabled,
        ui_owned: std::env::args().any(|arg| arg == "--ui-owned"),
    };

    DaemonCore::new(params)
        .context("failed to start daemon")?
        .run()
}

/// Parse an optional `--listen <ip>` override from the process args.
///
/// Mirrors the GUI's `src/main.rs`: a missing or malformed value prints a helpful
/// message to stderr and exits non-zero.
fn parse_listen_override() -> Option<IpAddr> {
    let args: Vec<String> = std::env::args().collect();
    let pos = args.iter().position(|a| a == "--listen")?;
    match args.get(pos + 1) {
        Some(addr_str) => match addr_str.parse::<IpAddr>() {
            Ok(addr) => Some(addr),
            Err(_) => {
                eprintln!("Invalid address for --listen: {addr_str}");
                eprintln!("Expected an IP address, e.g. --listen 0.0.0.0");
                std::process::exit(1);
            }
        },
        None => {
            eprintln!("--listen requires an address argument, e.g. --listen 0.0.0.0");
            std::process::exit(1);
        }
    }
}
