#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![cfg_attr(not(test), warn(clippy::unwrap_used, clippy::expect_used))]

// The entire UI/app layer (views, app coordinator, keybindings, action
// dispatch, logging, and the thin shim modules over the lower-level crates)
// lives in its own crate (`okena-app`) to keep it off the binary's hot compile
// path. The binary is now a thin entry point: it owns only `assets` and the
// `smoke_tests`, plus the allocator/bootstrap glue below.
//
// `okena-app` re-exports `okena-remote-server` as `okena_app::remote` and
// `okena-app-core`'s `settings`/`workspace` modules, so references that used to
// be `crate::remote` / `crate::settings` / `crate::workspace` are now
// `okena_app::remote` / `okena_app::settings` / `okena_app::workspace`.
mod assets;
#[cfg(test)]
mod smoke_tests;

use okena_app::{settings, workspace};

use gpui::*;
use gpui_component::theme::{Theme as GpuiComponentTheme, ThemeMode as GpuiThemeMode};
use okena_app::window_root::new_root;

use std::net::IpAddr;

// Global allocator. glibc malloc fragments badly under okena's high-churn,
// multi-threaded small-allocation workload, so we override it. When the dhat
// heap profiler is enabled we hand the global allocator over to dhat instead so
// it can record every allocation.
//
// Only one global allocator may exist, so the cfgs are mutually exclusive with
// precedence dhat > jemalloc(unix) > mimalloc:
//   - Unix  (Linux/macOS): jemalloc. Shares a small fixed set of arenas across
//     all threads (narenas:4 below) instead of mimalloc's per-thread heaps, so
//     okena's ~90 threads stop each pinning their own segments — the dominant
//     per-thread RSS overhead (cut anon heap ~440→180 MB).
//   - Windows: mimalloc (jemalloc/tikv-jemalloc-sys doesn't build under MSVC).
//   - Unix with `--features mimalloc` and jemalloc off: mimalloc, for A/B.
#[cfg(all(unix, feature = "jemalloc", not(feature = "dhat-heap")))]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

#[cfg(all(
    feature = "mimalloc",
    not(all(unix, feature = "jemalloc")),
    not(feature = "dhat-heap")
))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

// jemalloc runtime tuning, read from this weak symbol at init:
//   narenas:4        — cap arenas at 4 (vs jemalloc's default 4*ncpu), so many
//                      threads pack into a few shared arenas instead of spreading
//                      live data across dozens of half-used ones.
//   dirty_decay_ms:1000 / muzzy_decay_ms:0 — return freed pages to the OS
//                      promptly (muzzy immediately via MADV_DONTNEED) so RSS
//                      tracks live usage instead of high-water mark.
#[cfg(all(unix, feature = "jemalloc", not(feature = "dhat-heap")))]
#[allow(non_upper_case_globals)]
#[unsafe(export_name = "_rjem_malloc_conf")]
pub static MALLOC_CONF: &[u8] = b"narenas:4,dirty_decay_ms:1000,muzzy_decay_ms:0\0";

// Heap profiler (opt-in via `--features dhat-heap`). When enabled, dhat's
// allocator wraps the system allocator to record every allocation; the
// `Profiler` guard created at the top of `main` writes `dhat-heap.json` on exit.
#[cfg(feature = "dhat-heap")]
#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

/// Writes to both stderr and a log file simultaneously.
struct TeeWriter {
    stderr: std::io::Stderr,
    file: std::fs::File,
}

impl std::io::Write for TeeWriter {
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

/// Rotate one log without relying on platform-specific replacement semantics.
/// Windows does not let `rename` overwrite an existing destination, so remove
/// the old rotation target first and fail rather than truncating the active log.
fn rotate_log_file(active: &std::path::Path, previous: &std::path::Path) -> std::io::Result<()> {
    if !active.exists() {
        return Ok(());
    }
    match std::fs::remove_file(previous) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    std::fs::rename(active, previous)
}

use crate::assets::{Assets, embedded_fonts};
use okena_app::app::Okena;
use okena_app::app_menu::{MACOS_APP_MENU, MACOS_VIEW_MENU, MACOS_WINDOW_MENU, native_menu_items};
use okena_app::keybindings;
use okena_app::keybindings::Quit;
use okena_app::logging;
use okena_app::theme::{AppTheme, GlobalTheme, ThemeMode};
use okena_app::views::panels::toast::ToastManager;
use okena_app::workspace::persistence;
use okena_core::profiles;

/// Quit action handler.
fn quit(_: &Quit, cx: &mut App) {
    // NOTE: do NOT save workspace.json here. The GUI is a daemon client and its
    // Workspace is a read-only MIRROR (project/folder ids are prefixed
    // `remote:local-daemon:…`). The daemon is the single writer (§5) and owns
    // workspace.json; writing the mirror here clobbered it with prefixed-id /
    // empty-extra_windows garbage (corrupting projects + wiping multi-window
    // state on the next launch).

    cx.quit();
}

/// Set up macOS application menu
fn set_app_menus(cx: &mut App) {
    cx.set_menus(vec![
        Menu {
            name: "Okena".into(),
            disabled: false,
            items: native_menu_items(MACOS_APP_MENU),
        },
        Menu {
            name: "Edit".into(),
            disabled: false,
            items: vec![
                MenuItem::os_action("Undo", okena_app::keybindings::Copy, OsAction::Undo), // Using Copy as placeholder since we need an action
                MenuItem::os_action("Redo", okena_app::keybindings::Copy, OsAction::Redo),
                MenuItem::separator(),
                MenuItem::os_action("Cut", okena_app::keybindings::Copy, OsAction::Cut),
                MenuItem::os_action("Copy", okena_app::keybindings::Copy, OsAction::Copy),
                MenuItem::os_action("Paste", okena_app::keybindings::Paste, OsAction::Paste),
                MenuItem::os_action(
                    "Select All",
                    okena_app::keybindings::Copy,
                    OsAction::SelectAll,
                ),
            ],
        },
        Menu {
            name: "View".into(),
            disabled: false,
            items: native_menu_items(MACOS_VIEW_MENU),
        },
        Menu {
            name: "Window".into(),
            disabled: false,
            items: native_menu_items(MACOS_WINDOW_MENU),
        },
    ]);
}

/// Run the application in headless mode (no GUI, remote server only).
fn run_headless(listen_addr: Option<IpAddr>) -> anyhow::Result<()> {
    println!("Starting Okena in headless mode...");
    let app_settings = okena_workspace::settings::load_settings();
    let session_backend = app_settings.session_backend;
    let loaded_workspace = persistence::load_workspace_with_cleanup_for_shell(
        session_backend,
        &app_settings.default_shell,
    )
    .unwrap_or_else(|error| {
        log::error!(
            "Failed to load workspace: {}. A backup may have been saved to {:?}. Using default workspace.",
            error,
            persistence::get_workspace_path().with_extension("json.bak")
        );
        persistence::LoadedWorkspace {
            data: persistence::default_workspace(),
            stale_terminal_ids: Vec::new(),
        }
    });
    let listen_addrs =
        okena_remote_server::local::resolve_daemon_listen_addrs(listen_addr, &app_settings);
    let tls_enabled =
        listen_addrs.iter().any(|addr| !addr.is_loopback()) && app_settings.remote_tls_enabled;
    let params = okena_daemon_core::DaemonParams {
        workspace_data: loaded_workspace.data,
        stale_terminal_ids: loaded_workspace.stale_terminal_ids,
        settings: app_settings,
        session_backend,
        listen_addrs,
        tls_enabled,
        ui_owned: std::env::args().any(|arg| arg == "--ui-owned"),
    };
    okena_daemon_core::DaemonCore::new(params)?.run()
}

fn main() {
    if let Err(error) = okena_remote_server::local::remember_current_executable() {
        eprintln!("Warning: failed to remember executable path: {error}");
    }

    // Handle --version before initializing anything (used by updater validation)
    if std::env::args().any(|a| a == "--version") {
        println!("okena {}", okena_core::build_info::BUILD_INFO.version);
        return;
    }

    // `--ai-proxy <profile-root>`: the per-profile AI proxy the daemon starts.
    // Gated before profile resolution and logging; it has its own of both.
    if let Some(profile_root) = okena_ai::proxy_args(&std::env::args().collect::<Vec<_>>()) {
        if let Err(error) = okena_ai::run(profile_root) {
            eprintln!("AI proxy failed: {error:#}");
            std::process::exit(1);
        }
        return;
    }

    // Start heap profiling for the lifetime of the process. Held until `main`
    // returns, at which point dhat writes `dhat-heap.json` into the cwd.
    #[cfg(feature = "dhat-heap")]
    let _dhat = dhat::Profiler::new_heap();

    // An unknown or mistyped subcommand fails here, before profile resolution
    // and the start-up bookkeeping below write anything to the profile.
    if let Some(exit_code) = okena_cli::reject_unparsable_args() {
        std::process::exit(exit_code);
    }

    let args: Vec<String> = std::env::args().collect();

    // Handle --list-profiles before anything else
    if args.iter().any(|a| a == "--list-profiles") {
        profiles::list_profiles();
        return;
    }

    // Handle --new-profile <name>: create and launch with it
    let new_profile_name: Option<String> = args
        .iter()
        .position(|a| a == "--new-profile")
        .and_then(|pos| args.get(pos + 1).cloned());

    // Propagate the binary's version into okena-terminal so XTVERSION
    // responses identify as `okena(<version>)` rather than the library's
    // internal crate version.
    okena_terminal::terminal::set_app_version(env!("CARGO_PKG_VERSION"));

    // Give PTYs and sockets FD headroom (macOS' 256 soft default is stingy for
    // a multiplexer). The command bus separately caps concurrent subprocesses.
    okena_core::process::raise_fd_limit();

    // Parse --profile <id> (or --profile=<id>)
    let profile_flag: Option<String> = args
        .iter()
        .position(|a| a == "--profile" || a.starts_with("--profile="))
        .and_then(|pos| {
            let a = &args[pos];
            if let Some(val) = a.strip_prefix("--profile=") {
                Some(val.to_string())
            } else {
                args.get(pos + 1).cloned()
            }
        });

    // `claude-remote` runs as a Claude Code hook on every tool call, often
    // several at once: resolve the profile read-only and skip the start-up
    // bookkeeping below, which rewrites profile and version files.
    if args
        .get(1)
        .is_some_and(|arg| arg == okena_cli::CLAUDE_REMOTE_SUBCOMMAND)
    {
        match profiles::resolve_existing_profile(profile_flag) {
            Ok(paths) => profiles::init_profile(paths),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(0);
            }
        }
        std::process::exit(okena_cli::try_handle_cli().unwrap_or(0));
    }

    // If --new-profile was given, create the profile first then launch with it
    let effective_flag = if let Some(name) = new_profile_name {
        match profiles::create_profile(&name) {
            Ok(id) => {
                eprintln!("Created profile '{}' (id: {})", name, id);
                Some(id)
            }
            Err(e) => {
                eprintln!("Failed to create profile: {e}");
                std::process::exit(1);
            }
        }
    } else {
        profile_flag
    };

    // Resolve the active profile and register it as the process-wide global.
    // This must happen before logging (which uses the profile's log path) and
    // before CLI subcommands (which use config_dir() → profile root).
    let profile_paths = match profiles::resolve_active_profile(effective_flag) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    // SAFETY: called before any threads are spawned; no concurrent reads of the environment.
    unsafe { std::env::set_var("OKENA_PROFILE", &profile_paths.id) };
    // Pick the log filename BEFORE rotating/creating it. A single-binary daemon
    // (`okena --headless [--ui-owned]`) reuses this same `src/main.rs` logging
    // init as the GUI, so if both wrote `okena.log` they would rotate+clobber
    // each other's history (and the standalone `okena-daemon.log` tee — which
    // only exists in the separate `okena-daemon` binary — is never produced in
    // ui-owned mode). Give the headless process its own `okena-headless.log`
    // (with its own `.1` rotation) so the GUI's `okena.log` stays legible. This
    // mirrors the headless detection performed in full further down (explicit
    // `--headless`, or Linux `--listen`/`--remote` with no display); it is
    // recomputed here only because logging is initialized before that block.
    let log_is_headless = {
        let explicit_headless = args.iter().any(|a| a == "--headless");
        let wants_listen = args.iter().any(|a| a == "--listen" || a == "--remote");
        let has_display =
            std::env::var("DISPLAY").is_ok() || std::env::var("WAYLAND_DISPLAY").is_ok();
        explicit_headless || (cfg!(target_os = "linux") && wants_listen && !has_display)
    };
    let (profile_log, profile_log_prev) = if log_is_headless {
        (
            profile_paths.root.join("okena-headless.log"),
            profile_paths.root.join("okena-headless.log.1"),
        )
    } else {
        (
            profile_paths.log_path(),
            profile_paths.root.join("okena.log.1"),
        )
    };
    profiles::init_profile(profile_paths);

    // Migrate legacy flat-layout state into profiles/default/ if needed.
    // Runs before logging so messages go to stderr directly.
    if let Err(e) = profiles::migrate_legacy_layout_if_needed(profiles::current()) {
        eprintln!("Warning: profile migration failed: {e}");
    }

    // Snapshot the existing config BEFORE anything loads/migrates it, so an
    // upgrade can be reverted to an old-format config the previous binary reads.
    // Must run before load_settings()/load_workspace().
    {
        use okena_workspace::persistence::{
            SETTINGS_VERSION, WINDOW_LAYOUT_VERSION, WORKSPACE_VERSION,
        };
        let schema_versions = [
            profiles::SchemaVersion {
                file: "workspace.json",
                current: WORKSPACE_VERSION,
            },
            profiles::SchemaVersion {
                file: "settings.json",
                current: SETTINGS_VERSION,
            },
            profiles::SchemaVersion {
                file: "window-layout.json",
                current: WINDOW_LAYOUT_VERSION,
            },
        ];
        if let Err(e) = profiles::snapshot_configs_before_upgrade(
            profiles::current(),
            env!("CARGO_PKG_VERSION"),
            &schema_versions,
        ) {
            eprintln!("Warning: config snapshot failed: {e}");
        }
        profiles::record_app_version(profiles::current(), env!("CARGO_PKG_VERSION"));
    }

    // Handle CLI subcommands after profile is initialized so that helpers like
    // discover_server() read the right profile's remote.json.
    if let Some(exit_code) = okena_cli::try_handle_cli() {
        std::process::exit(exit_code);
    }

    // Started from inside an Okena pane (e.g. an agent running `okena`): a GUI
    // that stayed a child of that pane would inherit its session, stdio and
    // environment, and die with it. Start a detached instance instead, before
    // this process rotates the log the new one is about to rotate again.
    // `OKENA_ATTACH=1` keeps it attached (developing Okena inside Okena).
    let has_display = std::env::var("DISPLAY").is_ok() || std::env::var("WAYLAND_DISPLAY").is_ok();
    if !log_is_headless
        && (has_display || !cfg!(target_os = "linux"))
        && std::env::var_os("OKENA_TERMINAL_ID").is_some()
        && std::env::var_os("OKENA_ATTACH").is_none_or(|value| value != "1")
    {
        let relaunched =
            okena_remote_server::local::remember_current_executable().and_then(|exe| {
                let args = okena_core::profiles::relaunch_args(
                    std::env::args().skip(1),
                    &profiles::current().id,
                );
                okena_core::process::spawn_detached(&mut okena_core::process::app_launch_command(
                    &exe, &args,
                ))
            });
        if let Err(error) = relaunched {
            eprintln!("Failed to start Okena detached from this terminal: {error}");
            std::process::exit(1);
        }
        return;
    }

    // Set up file logging: rotate previous log, write to both stderr and file
    let log_target = (|| -> Option<env_logger::fmt::Target> {
        let root = &profiles::current().root;
        if let Err(error) = std::fs::create_dir_all(root) {
            eprintln!(
                "Warning: could not create log directory '{}': {error}",
                root.display()
            );
            return None;
        }
        if let Err(error) = rotate_log_file(&profile_log, &profile_log_prev) {
            eprintln!(
                "Warning: could not rotate log '{}' to '{}'; leaving the active log intact: {error}",
                profile_log.display(),
                profile_log_prev.display()
            );
            return None;
        }
        let file = match std::fs::File::create(&profile_log) {
            Ok(file) => file,
            Err(error) => {
                eprintln!(
                    "Warning: could not create log '{}': {error}",
                    profile_log.display()
                );
                return None;
            }
        };
        Some(env_logger::fmt::Target::Pipe(Box::new(TeeWriter {
            stderr: std::io::stderr(),
            file,
        })))
    })();

    // Build the effective filter: always capture errors and SlowGuard warnings
    // so freezes and panics land in okena.log regardless of what the user has
    // in RUST_LOG. User's RUST_LOG is appended last so they can refine further.
    let user_filter = std::env::var("RUST_LOG").ok().unwrap_or_default();
    let effective_filter = if user_filter.is_empty() {
        "info,okena_core::timing=warn".to_string()
    } else {
        format!("error,okena_core::timing=warn,{user_filter}")
    };
    let mut builder = env_logger::Builder::new();
    builder.parse_filters(&effective_filter);
    if let Some(target) = log_target {
        builder.target(target);
    }
    // Wrap the env_logger sink so logs also feed the in-app log console's
    // in-memory ring + runtime-reloadable capture filter (see crate::logging).
    logging::init(builder.build());

    // Log panics to okena.log (otherwise they only go to stderr which is lost)
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        log::error!("PANIC: {}\n{}", info, backtrace);
        default_hook(info);
    }));

    // Parse --remote and --listen flags
    let listen_addr: Option<IpAddr> = {
        if let Some(pos) = args.iter().position(|a| a == "--listen") {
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
        } else if args.iter().any(|a| a == "--remote") {
            // --remote without --listen: force-enable server on localhost
            Some(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
        } else {
            None
        }
    };

    // Determine headless mode:
    // 1. Explicit --headless flag
    // 2. Auto-detect on Linux: --listen provided but no DISPLAY/WAYLAND_DISPLAY
    let explicit_headless = args.iter().any(|a| a == "--headless");
    let headless =
        explicit_headless || (cfg!(target_os = "linux") && listen_addr.is_some() && !has_display);

    // Install the per-harness agent-session registry (resume command + transcript
    // parsing, dispatched by agent id). gpui-free, so it's shared by BOTH the
    // desktop and headless paths — do it before the branch below. The standalone
    // `okena-daemon` binary makes the same call from its own `main`.
    okena_agent_harnesses::install();

    if headless {
        // Self-restart handoff (single-binary `okena --headless` daemon): a
        // daemon restarting itself spawns this process with `--await-pid <old>`
        // (see okena_remote_server::routes::restart). Wait for the outgoing
        // daemon to exit before acquiring the lock (fail-fast against a live PID)
        // and binding a port. Bounded; on timeout we proceed and let the lock
        // surface the real error.
        if let Some(old_pid) = okena_remote_server::local::parse_await_pid(std::env::args()) {
            log::info!("restart: waiting for outgoing daemon (pid {old_pid}) to exit");
            let _ = okena_remote_server::local::wait_for_pid_exit(
                old_pid,
                std::time::Duration::from_secs(10),
            );
        }

        match okena_remote_server::local::complete_config_restore_if_requested() {
            Ok(true) => return,
            Ok(false) => {}
            Err(error) => {
                eprintln!("Failed to complete version revert: {error:#}");
                std::process::exit(1);
            }
        }

        if let Err(error) = run_headless(listen_addr) {
            eprintln!("Headless daemon failed: {error:#}");
            std::process::exit(1);
        }
        return;
    }

    if !has_display && cfg!(target_os = "linux") {
        eprintln!("No display server found (DISPLAY/WAYLAND_DISPLAY not set).");
        eprintln!("Use --headless [--listen <addr>] to run without a GUI.");
        std::process::exit(1);
    }

    Application::with_platform(gpui_platform::current_platform(false)).with_assets(Assets).run(move |cx: &mut App| {
        // Quit the app when the last window is closed (default on macOS is to keep running)
        cx.set_quit_mode(QuitMode::LastWindowClosed);

        // Register action handlers for menu items
        cx.on_action(quit);
        // Set up macOS application menu
        set_app_menus(cx);

        // Register embedded JetBrains Mono font
        #[allow(
            clippy::expect_used,
            reason = "embedded fonts ship with the binary — failure here means the build is broken"
        )]
        cx.text_system()
            .add_fonts(embedded_fonts())
            .expect("Failed to register embedded fonts");

        // Register keybindings
        keybindings::register_keybindings(cx);

        // Initialize toast notification system
        cx.set_global(ToastManager::new());

        // Initialize extension registry
        let mut ext_registry = okena_extensions::ExtensionRegistry::new();
        ext_registry.register(okena_ext_usage::register());
        ext_registry.register(okena_ext_grok::register());
        ext_registry.register(okena_ext_status::register());
        ext_registry.register(okena_ext_updater::register());
        cx.set_global(ext_registry);

        // Initialize updater (sets GlobalUpdateInfo global, cleans old binary)
        okena_ext_updater::init(env!("CARGO_PKG_VERSION"), cx);

        // Register theme provider for extensions
        cx.set_global(okena_extensions::GlobalThemeProvider(|cx| {
            okena_app::theme::theme(cx)
        }));

        // Register extension settings store (bridge for extensions and view crates to read/write settings).
        // Known namespaces map to individual AppSettings fields.
        // Unknown namespaces fall back to the generic extension_settings map.
        cx.set_global(okena_extensions::ExtensionSettingsStore::new(
            |namespace, cx| {
                let s = settings::settings_entity(cx).read(cx);
                match namespace {
                    "start_page_buttons" => serde_json::to_value(&s.settings.start_page_buttons).ok(),
                    "terminal" => {
                        serde_json::to_value(&okena_views_terminal::TerminalViewSettings {
                            font_size: s.settings.font_size,
                            line_height: s.settings.line_height,
                            font_family: s.settings.font_family.clone(),
                            cursor_style: s.settings.cursor_style,
                            cursor_blink: s.settings.cursor_blink,
                            show_focused_border: s.settings.show_focused_border,
                            show_shell_selector: s.settings.show_shell_selector,
                            auto_hide_single_terminal_header: s
                                .settings
                                .auto_hide_single_terminal_header,
                            show_name_when_inactive: s.settings.show_terminal_name_when_inactive,
                            idle_timeout_secs: s.settings.idle_timeout_secs,
                            color_tinted_background: s.settings.color_tinted_background,
                            file_opener: s.settings.file_opener.clone(),
                            default_shell: s.settings.default_shell.clone(),
                            hooks: s.settings.hooks.clone(),
                            ctrl_c_copies_selection: s.settings.terminal_ctrl_c_copies_selection,
                            right_click_opens_menu: s.settings.terminal_right_click_opens_menu,
                            drag_selects_in_mouse_mode: s
                                .settings
                                .terminal_drag_selects_in_mouse_mode,
                            double_click_selects_in_mouse_mode: s
                                .settings
                                .terminal_double_click_selects_in_mouse_mode,
                            option_as_meta: s.settings.terminal_option_as_meta,
                        }).ok()
                    }
                    "git" => {
                        let is_dark = okena_app::theme::theme(cx).is_dark();
                        serde_json::to_value(&okena_views_git::settings::GitViewSettings {
                            diff_view_mode: s.settings.diff_view_mode,
                            diff_ignore_whitespace: s.settings.diff_ignore_whitespace,
                            diff_wrap_lines: s.settings.diff_wrap_lines,
                            file_font_size: s.settings.file_font_size,
                            file_font_family: s.settings.file_font_family.clone(),
                            is_dark,
                        }).ok()
                    }
                    _ => {
                        s.settings.extension_settings.get(namespace).cloned()
                    }
                }
            },
            |namespace, value, cx| {
                match namespace {
                    "terminal" => {
                        if let Ok(tvs) = serde_json::from_value::<okena_views_terminal::TerminalViewSettings>(value) {
                            settings::settings_entity(cx).update(cx, |state, cx| {
                                state.settings.font_size = tvs.font_size;
                                state.settings.line_height = tvs.line_height;
                                state.settings.font_family = tvs.font_family;
                                state.settings.cursor_style = tvs.cursor_style;
                                state.settings.cursor_blink = tvs.cursor_blink;
                                state.settings.show_focused_border = tvs.show_focused_border;
                                state.settings.show_shell_selector = tvs.show_shell_selector;
                                state.settings.auto_hide_single_terminal_header =
                                    tvs.auto_hide_single_terminal_header;
                                state.settings.show_terminal_name_when_inactive =
                                    tvs.show_name_when_inactive;
                                state.settings.idle_timeout_secs = tvs.idle_timeout_secs;
                                state.settings.color_tinted_background = tvs.color_tinted_background;
                                state.settings.file_opener = tvs.file_opener;
                                state.settings.default_shell = tvs.default_shell;
                                state.settings.hooks = tvs.hooks;
                                state.settings.terminal_ctrl_c_copies_selection = tvs.ctrl_c_copies_selection;
                                state.settings.terminal_right_click_opens_menu = tvs.right_click_opens_menu;
                                state.settings.terminal_drag_selects_in_mouse_mode = tvs.drag_selects_in_mouse_mode;
                                state.settings.terminal_double_click_selects_in_mouse_mode = tvs.double_click_selects_in_mouse_mode;
                                state.settings.terminal_option_as_meta = tvs.option_as_meta;
                                state.save_and_notify(cx);
                            });
                        }
                    }
                    "git" => {
                        if let Ok(gs) = serde_json::from_value::<okena_views_git::settings::GitViewSettings>(value) {
                            settings::settings_entity(cx).update(cx, |state, cx| {
                                state.settings.diff_view_mode = gs.diff_view_mode;
                                state.settings.diff_ignore_whitespace = gs.diff_ignore_whitespace;
                                state.settings.diff_wrap_lines = gs.diff_wrap_lines;
                                state.settings.file_font_size = gs.file_font_size;
                                state.settings.file_font_family = gs.file_font_family;
                                state.save_and_notify(cx);
                            });
                        }
                    }
                    _ => {
                        settings::settings_entity(cx).update(cx, |state, cx| {
                            state.set_extension_setting(namespace, value, cx);
                        });
                    }
                }
            },
        ));

        // Initialize hook execution monitor
        cx.set_global(workspace::hook_monitor::HookMonitor::new());

        // Initialize global settings entity (must be before workspace load)
        let settings_entity = settings::init_settings(cx);
        keybindings::observe_start_page_shortcuts(cx);
        let app_settings = settings_entity.read(cx).get().clone();


        // The daemon owns the real workspace (it holds the instance lock +
        // workspace.json); the GUI is always a thin client and starts empty —
        // projects arrive via the mirror snapshot (apply_remote_snapshot) from
        // the loopback daemon connection registered in Okena::new.
        let mut workspace_data = workspace::state::WorkspaceData::empty();
        // Restore CLIENT-OWNED window layout (which windows are open + their OS
        // bounds + per-window viewport). This is presentation the GUI owns
        // locally — separate from the daemon's workspace.json. Populating it
        // before the main window opens restores main bounds (read below) and
        // lets the startup extras-observer in `Okena::new` reopen every extra
        // window the user had. Snapshots don't clobber it (apply_remote_snapshot
        // never overwrites main_window/extra_windows).
        let mut client_project_layouts = std::collections::HashMap::new();
        if let Some(layout) = persistence::load_window_layout() {
            workspace_data.main_window = layout.main_window;
            workspace_data.extra_windows = layout.extra_windows;
            workspace_data.service_panel_heights = layout.service_panel_heights;
            workspace_data.hook_panel_heights = layout.hook_panel_heights;
            client_project_layouts = layout.project_layouts;
        }

        // Create theme entity from settings, restoring custom theme if applicable
        let theme_entity = cx.new(|_cx| {
            let mut theme = AppTheme::new(app_settings.theme_mode, true);
            if app_settings.theme_mode == ThemeMode::Custom
                && let Some(ref custom_id) = app_settings.custom_theme_id {
                    for (info, colors) in okena_app::theme::load_custom_themes() {
                        if info.id == format!("custom:{}", custom_id) {
                            theme.set_custom_colors(colors);
                            break;
                        }
                    }
                }
            theme
        });
        cx.set_global(GlobalTheme(theme_entity.clone()));

        // Shared, cross-window hover state for the Switch Project overlay.
        // Hovering a project row publishes its id here; every window observes it
        // to ring-highlight the matching project panel (incl. other windows).
        let project_hover = cx.new(|_| okena_app::views::project_hover::ProjectHoverState::new());
        cx.set_global(okena_app::views::project_hover::GlobalProjectHover(project_hover));

        // Shared active-harness-view state: the sidebar renders the nav, the
        // window renders the view, and neither holds the other's entity.
        let harness_state = cx.new(|_| okena_workspace::harness_state::HarnessState::new());
        cx.set_global(okena_workspace::harness_state::GlobalHarnessState(
            harness_state,
        ));

        // Shared space-selector state, for the same reason: the app owns
        // settings, where the spaces live, and the sidebar draws the dots.
        let spaces_state = cx.new(|_| okena_workspace::spaces_state::SpacesState::new());
        cx.set_global(okena_workspace::spaces_state::GlobalSpacesState(
            spaces_state,
        ));
        {
            // Seed it, then keep it in step: adding, renaming, deleting or
            // switching a space is a settings change, and the selector must
            // follow every one of them without a restart.
            let settings = settings::settings_entity(cx);
            let publish = |entity: &gpui::Entity<settings::SettingsState>, cx: &mut gpui::App| {
                let held = entity.read(cx);
                let (spaces, active) = (
                    held.settings.spaces.clone(),
                    held.settings.active_space.clone(),
                );
                okena_workspace::spaces_state::publish_spaces(spaces, active, cx);
            };
            publish(&settings, cx);
            cx.observe(&settings, move |entity, cx| publish(&entity, cx))
                .detach();
        }

        // Memory each connected daemon measures for its terminals, filed by
        // the remote manager and read by the status bar, agent panel and sidebar.
        let process_memory =
            cx.new(|_| okena_workspace::process_memory::ProcessMemory::default());
        cx.set_global(okena_workspace::process_memory::GlobalProcessMemory(
            process_memory,
        ));

        // Extensions every connected daemon runs, filled from their snapshots.
        let extensions_state =
            cx.new(|_| okena_workspace::extensions_state::ExtensionsState::default());
        // Agents' destructive calls to an extension wait on the user: ask once
        // each, whichever window is open.
        cx.observe(&extensions_state, |state, cx| {
            okena_app::views::extension_agents::ask_pending_confirmations(&state, cx);
        })
        .detach();
        cx.set_global(okena_workspace::extensions_state::GlobalExtensions(
            extensions_state,
        ));

        // Register theme provider for okena-files crate
        cx.set_global(okena_files::theme::GlobalThemeProvider(|cx| {
            okena_app::theme::theme(cx)
        }));

        // Register UI font size provider for all crates
        cx.set_global(okena_ui::tokens::GlobalUiFontSize(|cx| {
            settings::settings_entity(cx).read(cx).settings.ui_font_size
        }));
        cx.set_global(okena_ui::tokens::GlobalUiFontFamily(|cx| {
            settings::settings_entity(cx)
                .read(cx)
                .settings
                .ui_font_family
                .clone()
                .into()
        }));
        cx.set_global(okena_ui::tokens::GlobalFileFontFamily(|cx| {
            settings::settings_entity(cx)
                .read(cx)
                .settings
                .file_font_family
                .clone()
                .into()
        }));

        // Status bar verbosity, read by the status-bar widgets that live in
        // other crates (usage bars, extension status pills).
        cx.set_global(okena_ui::metrics::GlobalStatusBarStyle(|cx| {
            settings::settings_entity(cx).read(cx).settings.status_bar.style
        }));

        // Status board, read by the sidebar, the column headers, the lanes and
        // the pane tint.
        cx.set_global(okena_ui::board::GlobalStatusBoard(|cx| {
            let board = &settings::settings_entity(cx).read(cx).settings.status_board;
            okena_ui::board::StatusBoard {
                enabled: board.enabled,
                columns: &board.columns,
                no_status_color: board.no_status_color,
                no_status_at: board.no_status_index(),
            }
        }));

        // NOTE: Terminal and git view settings are now served through
        // ExtensionSettingsStore (registered above) — no separate globals needed.

        // Discover-or-spawn the local headless daemon and mint a loopback token.
        // The desktop is always a thin client of this daemon, so a failure here
        // is fatal. Blocking (up to ~30s on a cold spawn). `Okena::new` registers
        // the loopback connection and (if we spawned it) owns the daemon's
        // lifecycle.
        let local_daemon = match okena_remote_server::local::ensure_local_daemon() {
            Ok(ensured) => ensured,
            Err(e) => {
                eprintln!("Failed to start local daemon: {e}");
                std::process::exit(1);
            }
        };
        if let Some(local_build) = cx
            .try_global::<okena_ext_updater::GlobalLocalBuild>()
            .map(|global| global.0.clone())
        {
            local_build.update(cx, |state, cx| {
                state.set_daemon_ui_owned(local_daemon.daemon.ui_owned, cx);
            });
        }

        // Create the main window
        #[allow(
            clippy::expect_used,
            reason = "main window creation failing at startup leaves nothing to recover into"
        )]
        cx.open_window(
            WindowOptions {
                // On Windows, disable platform titlebar entirely for custom titlebar
                // On macOS, use transparent titlebar with native traffic lights
                titlebar: if cfg!(target_os = "windows") {
                    None
                } else {
                    Some(TitlebarOptions {
                        title: Some("Okena".into()),
                        appears_transparent: true,
                        ..Default::default()
                    })
                },
                window_bounds: Some({
                    // Restore main window's last-known OS bounds so position
                    // (including which monitor) survives relaunch. Falls back
                    // to a default 1200x800 at origin (0,0) on first launch
                    // or if the persisted bounds are absent.
                    let persisted = workspace_data.main_window.os_bounds;
                    if let Some(b) = persisted {
                        WindowBounds::Windowed(Bounds {
                            origin: Point { x: px(b.origin_x), y: px(b.origin_y) },
                            size: Size { width: px(b.width), height: px(b.height) },
                        })
                    } else {
                        WindowBounds::Windowed(Bounds {
                            origin: Point::default(),
                            size: size(px(1200.0), px(800.0)),
                        })
                    }
                }),
                is_resizable: true,
                // On Windows, use client-side decorations for custom window controls
                window_decorations: Some(if cfg!(target_os = "windows") {
                    WindowDecorations::Client
                } else {
                    WindowDecorations::Server
                }),
                window_min_size: Some(Size {
                    width: px(400.0),
                    height: px(300.0),
                }),
                app_id: Some("okena".to_string()),
                ..okena_app::app::base_window_options()
            },
            |window, cx| {
                // Detect initial system appearance
                let is_dark = matches!(
                    window.appearance(),
                    WindowAppearance::Dark | WindowAppearance::VibrantDark
                );
                theme_entity.update(cx, |theme, _cx| {
                    theme.set_system_appearance(is_dark);
                });

                // Initialize gpui-component with correct theme from start
                gpui_component::init(cx);
                let gpui_mode = if is_dark { GpuiThemeMode::Dark } else { GpuiThemeMode::Light };
                GpuiComponentTheme::change(gpui_mode, Some(window), cx);

                // Set up appearance change observer
                let theme_for_observer = theme_entity.clone();
                window
                    .observe_window_appearance(move |window: &mut Window, cx: &mut App| {
                        let is_dark = matches!(
                            window.appearance(),
                            WindowAppearance::Dark | WindowAppearance::VibrantDark
                        );
                        theme_for_observer.update(cx, |theme, cx| {
                            theme.set_system_appearance(is_dark);
                            cx.notify();
                        });
                        // Sync gpui-component theme
                        let gpui_mode = if is_dark { GpuiThemeMode::Dark } else { GpuiThemeMode::Light };
                        GpuiComponentTheme::change(gpui_mode, Some(window), cx);
                    })
                    .detach();

                // Wire up content pane registration so remote activity events can notify terminal views
                okena_views_terminal::set_register_content_pane_fn(Box::new(|terminal_id, weak_content| {
                    let mut registry = okena_app::views::window::content_pane_registry().lock();
                    let panes = registry.entry(terminal_id).or_default();
                    // Re-layouts (e.g. workspace switch) re-register the same
                    // terminal, minting fresh panes. Drop dead weaks and skip an
                    // entity already present so the vec stays bounded by live
                    // viewers and a live pane isn't notified twice per activity event.
                    let new_id = weak_content.entity_id();
                    panes.retain(|w| w.upgrade().is_some());
                    if !panes.iter().any(|w| w.entity_id() == new_id) {
                        panes.push(weak_content);
                    }
                }));

                // Create the main app view wrapped in Root (required for gpui_component inputs)
                let okena = cx.new(|cx| {
                    Okena::new(
                        workspace_data,
                        client_project_layouts,
                        local_daemon,
                        window,
                        cx,
                    )
                });

                // Main owns the Okena coordinator. If it closes while extras
                // are still open, LastWindowClosed would otherwise leave
                // orphaned WindowViews running without the app root. Flag the
                // quit BEFORE cx.quit(): compositor quit-alls deliver a close
                // to every window, and pending extra-window forgets must not
                // commit during teardown or the final layout save loses them.
                let okena_for_close = okena.clone();
                window.on_window_should_close(cx, move |_window, cx| {
                    okena_for_close.read(cx).note_quitting();
                    cx.quit();
                    true
                });

                cx.new(|cx| new_root(okena, window, cx))
            },
        )
        .expect("Failed to create main window");

        if std::env::var("OKENA_ACTIVATE").is_ok() {
            cx.activate(true);
        }

    });
}

#[cfg(test)]
mod log_rotation_tests {
    use super::rotate_log_file;

    #[test]
    fn rotation_replaces_existing_previous_file_without_truncating_active() {
        let directory = std::env::temp_dir().join(format!(
            "okena-log-rotation-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock is after epoch")
                .as_nanos()
        ));
        std::fs::create_dir(&directory).expect("create log directory");
        let active = directory.join("okena-headless.log");
        let previous = directory.join("okena-headless.log.1");
        std::fs::write(&active, "active log").expect("write active log");
        std::fs::write(&previous, "old rotation").expect("write old rotation");

        rotate_log_file(&active, &previous).expect("rotate log");

        assert!(!active.exists());
        assert_eq!(
            std::fs::read_to_string(&previous).expect("read rotation"),
            "active log"
        );
        std::fs::remove_dir_all(directory).expect("remove log directory");
    }
}
