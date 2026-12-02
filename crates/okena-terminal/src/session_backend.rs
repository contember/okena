use serde::{Deserialize, Serialize};
#[cfg(windows)]
use std::collections::HashMap;
#[cfg(windows)]
use std::sync::Mutex;

/// Get the user's login shell, falling back to /bin/sh.
/// On Windows this is only called in the WSL session-backend path where the
/// result ends up inside a `wsl.exe -- sh -c "…"` command, so the /bin/sh
/// fallback is appropriate.
fn user_shell() -> String {
    std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string())
}

/// Backend for persistent terminal sessions
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SessionBackend {
    /// No persistence - direct shell
    None,
    /// Use tmux for session persistence
    Tmux,
    /// Use screen for session persistence
    Screen,
    /// Use dtach for minimal session persistence (no scrollback management)
    Dtach,
    /// Use psmux for session persistence on Windows (native ConPTY, tmux-compatible)
    Psmux,
    /// Auto-detect: prefer dtach > tmux > screen on Unix; psmux on Windows
    #[default]
    Auto,
}

impl SessionBackend {
    /// Parse from string (for env variable override). Infallible: unknown
    /// values fall back to `None`, so this is not a `FromStr` implementation.
    #[allow(dead_code)]
    pub fn parse_str(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "tmux" => Self::Tmux,
            "screen" => Self::Screen,
            "dtach" => Self::Dtach,
            "psmux" => Self::Psmux,
            "none" | "off" | "false" | "0" => Self::None,
            "auto" | "smart" | "on" | "true" | "1" => Self::Auto,
            _ => Self::None,
        }
    }

    /// Load from environment variable OKENA_SESSION_BACKEND
    /// Defaults to Auto if not set
    #[allow(dead_code)]
    pub fn from_env() -> Self {
        std::env::var("OKENA_SESSION_BACKEND")
            .map(|s| Self::parse_str(&s))
            .unwrap_or_default()
    }

    /// Resolve Auto to a concrete backend based on availability
    pub fn resolve(self) -> ResolvedBackend {
        match self {
            Self::None => ResolvedBackend::None,
            Self::Tmux => {
                if is_tmux_available() {
                    ResolvedBackend::Tmux
                } else {
                    log::warn!("tmux requested but not available, falling back to none");
                    ResolvedBackend::None
                }
            }
            Self::Screen => {
                if is_screen_available() {
                    ResolvedBackend::Screen
                } else {
                    log::warn!("screen requested but not available, falling back to none");
                    ResolvedBackend::None
                }
            }
            Self::Dtach => {
                if is_dtach_available() {
                    ResolvedBackend::Dtach
                } else {
                    log::warn!("dtach requested but not available, falling back to none");
                    ResolvedBackend::None
                }
            }
            Self::Psmux => {
                if let Some(backend) = resolve_psmux_backend() {
                    backend
                } else {
                    log::warn!("psmux requested but not available, falling back to none");
                    ResolvedBackend::None
                }
            }
            Self::Auto => {
                // On Windows, psmux is the only native session backend (dtach/tmux/screen
                // require a Unix shell). On Unix, prefer dtach (minimal, no scrollback
                // interference) then tmux, then screen.
                #[cfg(windows)]
                {
                    if let Some(backend) = resolve_psmux_backend() {
                        log::info!("Auto-detected psmux for session persistence");
                        backend
                    } else {
                        log::info!("No session backend available, sessions won't persist");
                        ResolvedBackend::None
                    }
                }
                #[cfg(not(windows))]
                {
                    if is_dtach_available() {
                        log::info!("Auto-detected dtach for session persistence");
                        ResolvedBackend::Dtach
                    } else if is_tmux_available() {
                        log::info!("Auto-detected tmux for session persistence");
                        ResolvedBackend::Tmux
                    } else if is_screen_available() {
                        log::info!("Auto-detected screen for session persistence");
                        ResolvedBackend::Screen
                    } else {
                        log::info!("No session backend available, sessions won't persist");
                        ResolvedBackend::None
                    }
                }
            }
        }
    }

    /// Get display name for UI
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::None => "None (Direct Shell)",
            Self::Auto => "Auto (best available)",
            Self::Tmux => "tmux",
            Self::Screen => "screen",
            Self::Dtach => "dtach (minimal)",
            Self::Psmux => "psmux (Windows)",
        }
    }

    /// Get all variants for UI dropdown
    pub fn all_variants() -> &'static [SessionBackend] {
        &[
            SessionBackend::Auto,
            #[cfg(not(windows))]
            SessionBackend::Dtach,
            #[cfg(not(windows))]
            SessionBackend::Tmux,
            #[cfg(not(windows))]
            SessionBackend::Screen,
            #[cfg(windows)]
            SessionBackend::Psmux,
            SessionBackend::None,
        ]
    }
}

/// Resolved (concrete) backend - no Auto variant
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedBackend {
    None,
    Tmux,
    Screen,
    Dtach,
    Psmux { direct_argv: bool },
}

/// Exact command requested for a newly-created persistent session.
///
/// `ShellScript` preserves the historical API used by Unix backends. `Program`
/// keeps the executable and argv boundary intact for host-Windows psmux, where
/// rebuilding a cmd wrapper from only the script would lose flags such as
/// delayed expansion (`/V:ON`).
#[derive(Debug, Clone, Copy)]
pub enum SessionCommand<'a> {
    ShellScript(&'a str),
    Program {
        program: &'a str,
        args: &'a [String],
    },
}

/// Session-name prefix for Okena-managed persistent sessions (tmux/screen/dtach).
/// Shared by the session-name builder and the dtach socket-GC filter so cleanup
/// only ever considers our own `tm-*.sock` files — never the local daemon socket
/// (`<16hex>.sock`) that lives in the same runtime dir.
pub const SESSION_NAME_PREFIX: &str = "tm-";

impl ResolvedBackend {
    /// Check if this backend supports session persistence
    pub fn supports_persistence(&self) -> bool {
        !matches!(self, Self::None)
    }

    /// Generate a session name for a terminal ID
    /// Uses a prefix to avoid conflicts with user sessions
    pub fn session_name(&self, terminal_id: &str) -> String {
        // Use short prefix + first 8 chars of UUID to keep it manageable
        let short_id = if terminal_id.len() > 8 {
            &terminal_id[..8]
        } else {
            terminal_id
        };
        format!("{SESSION_NAME_PREFIX}{short_id}")
    }

    /// Get the socket path for dtach sessions
    /// Returns None for non-dtach backends
    #[allow(dead_code)]
    pub fn socket_path(&self, terminal_id: &str) -> Option<std::path::PathBuf> {
        if !matches!(self, Self::Dtach) {
            return None;
        }
        Some(get_dtach_socket_path(terminal_id))
    }

    /// Build the command to create or attach to a session
    /// Returns (program, args) tuple
    /// When `command` is Some, the session runs that command instead of the default shell.
    /// `extra_env` is injected into newly-created sessions where the backend supports it
    /// (e.g. tmux's `-e KEY=VAL`), so vars set after a long-running daemon was started
    /// still reach the shell.
    pub fn build_command(
        &self,
        session_name: &str,
        cwd: &str,
        command: Option<&str>,
        extra_env: &[(String, Option<String>)],
    ) -> Option<(String, Vec<String>)> {
        self.build_command_with_custom(
            session_name,
            cwd,
            command.map(SessionCommand::ShellScript),
            extra_env,
        )
    }

    /// Build a session command while preserving an exact custom executable and argv.
    pub fn build_command_with_custom(
        &self,
        session_name: &str,
        cwd: &str,
        command: Option<SessionCommand<'_>>,
        extra_env: &[(String, Option<String>)],
    ) -> Option<(String, Vec<String>)> {
        match self {
            Self::None => None,
            Self::Tmux => {
                // Use sh -c to properly chain tmux commands
                // \; is tmux command separator - since args are passed directly via CommandBuilder
                // (not through shell parsing), we only need single escape level
                // has-session || new-session -d, then attach-session: create if missing, attach
                // -s: session name
                // -c: start directory
                // set status off: hide tmux status bar (we have our own UI)
                // set mouse on: enable mouse for scrolling
                // set default-terminal: ensure inner TERM supports 256color
                // set terminal-features + terminal-overrides: enable 24-bit truecolor (RGB)
                // set automatic-rename off: prevent shell from overwriting window name
                // rename-window: set meaningful window name from directory
                let window_name = extract_dir_name(cwd);
                let initial_program = match command {
                    Some(SessionCommand::ShellScript(cmd)) => {
                        let sh = user_shell();
                        format!(" {} '-ic' {}", shell_escape(&sh), shell_escape(cmd))
                    }
                    Some(SessionCommand::Program { program, args }) => {
                        if args.is_empty() {
                            // tmux runs a single command string in a shell.
                            let exec = format!("exec {}", shell_escape(program));
                            format!(" {}", shell_escape(&exec))
                        } else {
                            let mut parts = Vec::with_capacity(args.len() + 1);
                            parts.push(shell_escape(program));
                            parts.extend(args.iter().map(|arg| shell_escape(arg)));
                            format!(" {}", parts.join(" "))
                        }
                    }
                    None => String::new(),
                };
                // -e KEY=VAL flags reach the shell even when attaching to a
                // pre-existing tmux server whose global env predates Okena.
                let env_args: String = extra_env
                    .iter()
                    .filter_map(|(k, v)| {
                        v.as_ref()
                            .map(|val| format!(" -e {}", shell_escape(&format!("{k}={val}"))))
                    })
                    .collect();
                // For removals there is no `-e` equivalent: clear the var from the
                // session environment so later splits/panes don't inherit a stale
                // value. (The very first pane is handled by `env_remove` on the
                // tmux client, which a freshly-started server inherits.)
                let unset_args: String = extra_env
                    .iter()
                    .filter(|(_, v)| v.is_none())
                    .map(|(k, _)| format!(" \\; set-environment -u {}", shell_escape(k)))
                    .collect();
                // Create detached, then attach: `-e` values (the AI proxy URL
                // carries a secret token) stay out of the long-lived client's
                // argv, which other local users can read.
                let target = shell_escape(&format!("={session_name}"));
                let tmux_cmd = format!(
                    "tmux has-session -t {target} 2>/dev/null || tmux new-session -d{} -s {} -c {}{}; exec tmux attach-session -t {target} \\; set status off \\; set mouse on \\; set default-terminal xterm-256color \\; set terminal-features 'xterm-256color:RGB' \\; set -as terminal-overrides ',xterm-256color:Tc' \\; set-window-option automatic-rename off \\; rename-window {}{}",
                    env_args,
                    shell_escape(session_name),
                    shell_escape(cwd),
                    initial_program,
                    shell_escape(&window_name),
                    unset_args
                );
                Some(("sh".to_string(), vec!["-c".to_string(), tmux_cmd]))
            }
            Self::Screen => {
                // Note: screen doesn't have a direct way to set cwd, we'll handle that separately
                let rc_dir = shell_escape(&okena_runtime_dir().to_string_lossy());
                let script =
                    screen_launch_script(&rc_dir, &screen_session_args(session_name, command));
                Some(("sh".to_string(), vec!["-c".to_string(), script]))
            }
            Self::Dtach => {
                // dtach -A <socket> -E -r winch <shell>
                // -A: attach if exists, create if not
                // -E: disable detach character (^\ won't detach)
                // -r winch: use SIGWINCH for redraw (needed for apps like less, vim)
                //
                // We use sh -c to:
                // 1. Create the socket directory if needed
                // 2. cd to the working directory
                // 3. Run dtach with the user's shell (or custom command)
                let socket_path = get_dtach_socket_path(session_name);
                let program = match command {
                    Some(SessionCommand::ShellScript(cmd)) => {
                        let sh = user_shell();
                        format!("{} -ic {}", shell_escape(&sh), shell_escape(cmd))
                    }
                    Some(SessionCommand::Program { program, args }) => {
                        let mut parts = Vec::with_capacity(args.len() + 1);
                        parts.push(shell_escape(program));
                        parts.extend(args.iter().map(|arg| shell_escape(arg)));
                        parts.join(" ")
                    }
                    None => shell_escape(&user_shell()),
                };

                let parent = socket_path.parent().and_then(|p| p.to_str())?;
                let socket = socket_path.to_str()?;
                let dtach_cmd = format!(
                    "mkdir -p {} && cd {} && exec dtach -A {} -E -r winch {}",
                    shell_escape(parent),
                    shell_escape(cwd),
                    shell_escape(socket),
                    program
                );
                Some(("sh".to_string(), vec!["-c".to_string(), dtach_cmd]))
            }
            Self::Psmux { direct_argv } => {
                // psmux speaks tmux command language but we bypass any host shell:
                // Windows cmd.exe doesn't honor sh-style single-quoting, and we have
                // no need for it — `;` is psmux's literal command separator when
                // received as its own argv token (no `\;` shell escaping required).
                //
                // The initial pane runs psmux's configured default-shell (PowerShell
                // on a fresh install). Okena's `default_shell` setting is currently
                // not propagated into the session — users wanting `cmd.exe` etc.
                // inside persistent sessions need to set `default-shell` in
                // `~/.psmux.conf`.
                let window_name = extract_dir_name(cwd);
                let mut args = vec!["new-session".to_string(), "-A".to_string()];
                // -e KEY=VAL injects sets; removals (None) have no new-session
                // flag, so they're applied as `set-environment -u` commands
                // below — mirroring the tmux backend.
                for (k, v) in extra_env {
                    if let Some(val) = v {
                        args.push("-e".to_string());
                        args.push(format!("{k}={val}"));
                    }
                }
                args.push("-s".to_string());
                args.push(session_name.to_string());
                args.push("-c".to_string());
                args.push(cwd.to_string());
                if let Some(command) = command {
                    if *direct_argv {
                        // Without `--`, psmux joins the arguments into a script
                        // for its default shell, which can reinterpret cmd syntax.
                        args.push("--".to_string());
                    }
                    match command {
                        SessionCommand::ShellScript(cmd) => {
                            // Preserve the legacy script API through cmd.exe.
                            args.push("cmd.exe".to_string());
                            args.push("/c".to_string());
                            args.push(cmd.to_string());
                        }
                        SessionCommand::Program {
                            program,
                            args: command_args,
                        } => {
                            args.push(program.to_string());
                            args.extend(command_args.iter().cloned());
                        }
                    }
                }
                let push_cmd = |args: &mut Vec<String>, parts: &[&str]| {
                    args.push(";".to_string());
                    for p in parts {
                        args.push((*p).to_string());
                    }
                };
                push_cmd(&mut args, &["set", "status", "off"]);
                push_cmd(&mut args, &["set", "mouse", "on"]);
                push_cmd(&mut args, &["set-window-option", "automatic-rename", "off"]);
                args.push(";".to_string());
                args.push("rename-window".to_string());
                args.push(window_name);
                // Clear any env vars marked for removal so later panes don't
                // inherit a stale value (parallels the tmux `set-environment -u`).
                for (k, v) in extra_env {
                    if v.is_none() {
                        push_cmd(&mut args, &["set-environment", "-u", k.as_str()]);
                    }
                }
                Some(("psmux".to_string(), args))
            }
        }
    }

    /// The argv of a new session's program prefixed with `launcher` (the
    /// pane's scope launcher, see [`crate::pane_scope`]). With no `command`,
    /// the program is the user's shell, started as each backend would start it.
    pub fn launched_program_argv(
        &self,
        launcher: Vec<String>,
        command: Option<SessionCommand<'_>>,
    ) -> Vec<String> {
        let mut argv = launcher;
        match command {
            Some(SessionCommand::ShellScript(cmd)) => {
                argv.extend([user_shell(), "-ic".to_string(), cmd.to_string()]);
            }
            Some(SessionCommand::Program { program, args }) => {
                argv.push(program.to_string());
                argv.extend(args.iter().cloned());
            }
            None => {
                argv.push(user_shell());
                // tmux starts its default shell as a login shell.
                if matches!(self, Self::Tmux) {
                    argv.push("-l".to_string());
                }
            }
        }
        argv
    }

    /// Stop a persistent session. Success means both the kill command and a
    /// bounded liveness probe confirm that the session no longer exists.
    pub fn kill_session(&self, session_name: &str) -> bool {
        match self {
            Self::None => true,
            Self::Tmux | Self::Screen | Self::Psmux { .. } => self.kill_session_with_executor(
                session_name,
                session_backend_output,
                std::time::Duration::from_secs(2),
            ),
            Self::Dtach => {
                let socket_path = get_dtach_socket_path(session_name);
                let mode_state_path = dtach_mode_state_path(&socket_path);
                if socket_path.exists() {
                    #[cfg(unix)]
                    if !terminate_dtach_process_tree(&socket_path, session_name) {
                        // Keep the socket path as the durable retry handle. Unlinking
                        // it while either the master or its child tree survives is
                        // what made leaked agent trees invisible to later cleanup.
                        return false;
                    }

                    if let Err(error) = std::fs::remove_file(&socket_path)
                        && error.kind() != std::io::ErrorKind::NotFound
                    {
                        log::error!("failed to remove dtach socket {:?}: {}", socket_path, error);
                        return false;
                    }
                    log::debug!("Removed dtach socket: {:?}", socket_path);
                }
                #[cfg(unix)]
                let _ = std::fs::remove_file(crate::dtach_pool::owner_tag_path(&socket_path));
                if let Err(error) = std::fs::remove_file(&mode_state_path)
                    && error.kind() != std::io::ErrorKind::NotFound
                {
                    log::warn!(
                        "failed to remove dtach mode state {:?}: {}",
                        mode_state_path,
                        error
                    );
                }
                true
            }
        }
    }

    fn kill_session_with_executor(
        &self,
        session_name: &str,
        mut execute: impl FnMut(&str, &[&str]) -> std::io::Result<std::process::Output>,
        timeout: std::time::Duration,
    ) -> bool {
        let (program, kill_args, probe_args) = match self {
            Self::Tmux => (
                "tmux",
                vec!["kill-session", "-t", session_name],
                vec!["has-session", "-t", session_name],
            ),
            Self::Screen => (
                "screen",
                vec!["-S", session_name, "-X", "quit"],
                vec!["-S", session_name, "-Q", "select", "."],
            ),
            Self::Psmux { .. } => (
                "psmux",
                vec!["kill-session", "-t", session_name],
                vec!["has-session", "-t", session_name],
            ),
            Self::None | Self::Dtach => unreachable!("backend does not use command verification"),
        };
        verify_session_kill(
            execute(program, &kill_args),
            || execute(program, &probe_args).map(|output| output.status.success()),
            timeout,
        )
    }
}

/// A command for a session-backend tool (`tmux`, `screen`, `dtach`, `psmux`),
/// with the extended PATH on macOS.
///
/// An app bundle inherits a minimal PATH — `/usr/bin:/bin:/usr/sbin:/sbin` —
/// which misses Homebrew, so a bare `tmux` spawn fails with `NotFound`. Every
/// caller reads that as "no session" and falls back to the attach process, so
/// the PATH has to be extended here rather than left to the caller.
pub(crate) fn session_backend_command(program: &str) -> std::process::Command {
    #![allow(unused_mut)]
    #[cfg(windows)]
    let psmux = (program == "psmux").then(psmux_program);
    #[cfg(windows)]
    let program = psmux.as_deref().unwrap_or(program);
    let mut command = crate::process::command(program);
    #[cfg(target_os = "macos")]
    command.env("PATH", get_extended_path());
    command
}

fn session_backend_output(program: &str, args: &[&str]) -> std::io::Result<std::process::Output> {
    let mut command = session_backend_command(program);
    command.args(args);
    crate::process::safe_output(&mut command)
}

fn verify_session_kill(
    kill_result: std::io::Result<std::process::Output>,
    mut session_is_live: impl FnMut() -> std::io::Result<bool>,
    timeout: std::time::Duration,
) -> bool {
    match kill_result {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            // A session that already ended makes the kill exit non-zero
            // (`tmux`: "can't find session", `screen`: "No screen session
            // found."). The liveness probe is authoritative for what teardown
            // actually needs, so fall through instead of reporting a failure
            // for work that is already done.
            log::debug!(
                "session kill command exited with {}; verifying liveness",
                output.status
            );
        }
        Err(error) => {
            log::error!("failed to run session kill command: {error}");
            return false;
        }
    }

    let deadline = std::time::Instant::now() + timeout;
    loop {
        match session_is_live() {
            Ok(false) => return true,
            Ok(true) if std::time::Instant::now() >= deadline => {
                log::error!("session survived bounded kill verification");
                return false;
            }
            Ok(true) => std::thread::sleep(std::time::Duration::from_millis(20)),
            Err(error) => {
                log::error!("failed to verify session liveness: {error}");
                return false;
            }
        }
    }
}

#[cfg(unix)]
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct TrackedProcess {
    pid: i32,
    /// Platform process-birth marker. Revalidating this before every signal
    /// prevents a recycled PID from targeting an unrelated process.
    start_marker: Option<u128>,
}

#[cfg(unix)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct OwnedPtyProcessSession {
    session_id: i32,
    leader: TrackedProcess,
}

#[cfg(unix)]
fn raw_process_is_alive(pid: i32) -> bool {
    // SAFETY: signal 0 performs existence/permission checking only and takes no
    // pointers. All callers pass a positive PID discovered from process state.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[cfg(target_os = "macos")]
fn process_start_marker(pid: i32) -> Option<u128> {
    let (seconds, micros) = crate::macos_proc::process_start_time(pid as u32)?;
    Some(((seconds as u128) << 64) | micros as u128)
}

#[cfg(any(target_os = "linux", test))]
fn parse_linux_process_stat(stat: &str) -> Option<(i32, i32, u8, u64)> {
    // `comm` is parenthesized and may itself contain spaces or `)`; the final
    // ") " delimiter is the only safe place to begin fixed-field parsing.
    let suffix = stat.rsplit_once(") ")?.1;
    let fields: Vec<&str> = suffix.split_whitespace().collect();
    let state = *fields.first()?.as_bytes().first()?; // field 3
    let parent_pid = fields.get(1)?.parse().ok()?; // field 4
    let session_id = fields.get(3)?.parse().ok()?; // field 6
    let start_ticks = fields.get(19)?.parse().ok()?; // field 22
    Some((parent_pid, session_id, state, start_ticks))
}

#[cfg(target_os = "linux")]
fn linux_process_stat(pid: i32) -> Option<(i32, i32, u8, u64)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_linux_process_stat(&stat)
}

#[cfg(target_os = "linux")]
fn process_start_marker(pid: i32) -> Option<u128> {
    linux_process_stat(pid).map(|(_, _, _, start_ticks)| start_ticks as u128)
}

#[cfg(all(unix, not(target_os = "linux"), not(target_os = "macos")))]
fn process_start_marker(_pid: i32) -> Option<u128> {
    None
}

#[cfg(unix)]
fn tracked_process(pid: i32) -> Option<TrackedProcess> {
    let start_marker = process_start_marker(pid);
    (start_marker.is_some() || raw_process_is_alive(pid))
        .then_some(TrackedProcess { pid, start_marker })
}

#[cfg(target_os = "linux")]
fn same_process_is_alive(process: TrackedProcess) -> bool {
    let Some((_, _, state, start_ticks)) = linux_process_stat(process.pid) else {
        return false;
    };
    // A killed child remains in /proc as a zombie until its stopped dtach
    // parent resumes and reaps it. It is already dead and must not make a
    // verified teardown fail merely because the birth marker still matches.
    state != b'Z' && process.start_marker == Some(start_ticks as u128)
}

#[cfg(target_os = "macos")]
fn same_process_is_alive(process: TrackedProcess) -> bool {
    !crate::macos_proc::process_is_zombie(process.pid as u32)
        && process
            .start_marker
            .is_some_and(|marker| process_start_marker(process.pid) == Some(marker))
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn same_process_is_alive(process: TrackedProcess) -> bool {
    match process.start_marker {
        Some(marker) => process_start_marker(process.pid) == Some(marker),
        None => raw_process_is_alive(process.pid),
    }
}

#[cfg(target_os = "macos")]
fn process_tree_snapshot() -> std::collections::HashMap<i32, Vec<i32>> {
    crate::macos_proc::process_tree()
        .into_iter()
        .map(|(parent, children)| {
            (
                parent as i32,
                children.into_iter().map(|pid| pid as i32).collect(),
            )
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn process_tree_snapshot() -> std::collections::HashMap<i32, Vec<i32>> {
    let mut tree = std::collections::HashMap::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return tree;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<i32>().ok())
        else {
            continue;
        };
        if let Some((parent_pid, _, _, _)) = linux_process_stat(pid) {
            tree.entry(parent_pid).or_insert_with(Vec::new).push(pid);
        }
    }
    tree
}

#[cfg(all(unix, not(target_os = "linux"), not(target_os = "macos")))]
fn process_tree_snapshot() -> std::collections::HashMap<i32, Vec<i32>> {
    let mut tree = std::collections::HashMap::new();
    let Ok(output) = crate::process::command("ps")
        .args(["-axo", "pid=,ppid="])
        .output()
    else {
        return tree;
    };
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut fields = line.split_whitespace();
        let (Some(pid), Some(parent)) = (fields.next(), fields.next()) else {
            continue;
        };
        if let (Ok(pid), Ok(parent)) = (pid.parse::<i32>(), parent.parse::<i32>()) {
            tree.entry(parent).or_insert_with(Vec::new).push(pid);
        }
    }
    tree
}

#[cfg(unix)]
fn tracked_descendants(roots: &[TrackedProcess]) -> Vec<TrackedProcess> {
    fn visit(
        pid: i32,
        tree: &std::collections::HashMap<i32, Vec<i32>>,
        visited: &mut std::collections::HashSet<i32>,
        descendants: &mut Vec<TrackedProcess>,
    ) {
        let Some(children) = tree.get(&pid) else {
            return;
        };
        for &child in children {
            if !visited.insert(child) {
                continue;
            }
            visit(child, tree, visited, descendants);
            if let Some(process) = tracked_process(child) {
                descendants.push(process);
            }
        }
    }

    let tree = process_tree_snapshot();
    let mut visited: std::collections::HashSet<i32> =
        roots.iter().map(|process| process.pid).collect();
    let mut descendants = Vec::new();
    for &root in roots {
        if same_process_is_alive(root) {
            visit(root.pid, &tree, &mut visited, &mut descendants);
        }
    }
    descendants
}

/// `roots` and every process below them, in no particular order.
#[cfg(target_os = "linux")]
pub(crate) fn process_and_descendants(roots: &[i32]) -> Vec<i32> {
    let tree = process_tree_snapshot();
    let mut seen: std::collections::HashSet<i32> = std::collections::HashSet::new();
    let mut pending: Vec<i32> = roots
        .iter()
        .copied()
        .filter(|&pid| raw_process_is_alive(pid))
        .collect();
    while let Some(pid) = pending.pop() {
        if seen.insert(pid) {
            pending.extend(tree.get(&pid).into_iter().flatten().copied());
        }
    }
    seen.into_iter().collect()
}

/// The programs a live dtach session runs: the children of its master.
#[cfg(target_os = "linux")]
pub(crate) fn dtach_session_programs(session_name: &str) -> Vec<i32> {
    let masters = dtach_socket_holders(&get_dtach_socket_path(session_name));
    if masters.is_empty() {
        return Vec::new();
    }
    let tree = process_tree_snapshot();
    masters
        .iter()
        .flat_map(|master| tree.get(master).into_iter().flatten().copied())
        .collect()
}

#[cfg(unix)]
fn signal_tracked_processes(processes: &[TrackedProcess], signal: i32, context: &str) {
    for &process in processes {
        if !same_process_is_alive(process) {
            continue;
        }
        // SAFETY: `kill(2)` takes plain integer values and no pointers. The PID
        // has just been revalidated against its platform birth marker.
        unsafe {
            libc::kill(process.pid, signal);
        }
        log::debug!(
            "Sent signal {signal} to process {} for {context}",
            process.pid
        );
    }
}

/// Record the private process session created by `forkpty` for a direct PTY.
/// Requiring the child to be its leader prevents a bad probe from ever naming
/// Okena's own session as a teardown target.
#[cfg(unix)]
pub(crate) fn owned_pty_process_session(child_pid: u32) -> Option<OwnedPtyProcessSession> {
    let child_pid = i32::try_from(child_pid).ok()?;
    // SAFETY: `getsid` takes a numeric PID and does not dereference pointers.
    let session_id = unsafe { libc::getsid(child_pid) };
    // SAFETY: PID 0 asks for the calling process's session.
    let own_session_id = unsafe { libc::getsid(0) };
    if session_id <= 1 || session_id != child_pid || session_id == own_session_id {
        return None;
    }
    let leader = tracked_process(child_pid)?;
    leader.start_marker?;
    Some(OwnedPtyProcessSession { session_id, leader })
}

#[cfg(target_os = "linux")]
fn tracked_process_session_members(session_id: i32) -> Option<Vec<TrackedProcess>> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return None;
    };
    Some(
        entries
            .flatten()
            .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
            .filter(|pid| {
                linux_process_stat(*pid)
                    .is_some_and(|(_, sid, state, _)| sid == session_id && state != b'Z')
            })
            .filter_map(tracked_process)
            .collect(),
    )
}

#[cfg(target_os = "macos")]
fn tracked_process_session_members(session_id: i32) -> Option<Vec<TrackedProcess>> {
    Some(
        crate::macos_proc::all_pids()?
            .into_iter()
            .filter_map(|pid| i32::try_from(pid).ok())
            .filter(|pid| {
                // SAFETY: `getsid` takes a numeric PID and does not dereference pointers.
                unsafe { libc::getsid(*pid) == session_id }
            })
            .filter_map(tracked_process)
            .filter(|process| same_process_is_alive(*process))
            .collect(),
    )
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn tracked_process_session_members(session_id: i32) -> Option<Vec<TrackedProcess>> {
    let Ok(output) =
        crate::process::safe_output(crate::process::command("ps").args(["-axo", "pid=,sid="]))
    else {
        return None;
    };
    if !output.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                let pid = fields.next()?.parse::<i32>().ok()?;
                let sid = fields.next()?.parse::<i32>().ok()?;
                (sid == session_id).then_some(pid)
            })
            .filter_map(tracked_process)
            .filter(|process| same_process_is_alive(*process))
            .collect(),
    )
}

/// Stop and kill every process still attached to a direct PTY session.
/// `portable_pty::Child` reaps the leader after this verified kill.
#[cfg(unix)]
pub(crate) fn terminate_pty_process_session(
    session: OwnedPtyProcessSession,
    terminal_id: &str,
) -> bool {
    let session_id = session.session_id;
    // SAFETY: PID 0 asks for the calling process's session.
    let own_session_id = unsafe { libc::getsid(0) };
    if session_id <= 1 || session_id == own_session_id {
        log::error!(
            "Refusing to terminate invalid PTY session {session_id} for terminal {terminal_id}"
        );
        return false;
    }
    if tracked_process(session_id).is_some_and(|leader| leader != session.leader) {
        log::info!(
            "PTY session {session_id} for terminal {terminal_id} already ended; recycled leader preserved"
        );
        return true;
    }

    let context = format!("terminal {terminal_id}");
    let Some((members, quiesced)) =
        freeze_process_tree(&context, || tracked_process_session_members(session_id))
    else {
        log::error!("Could not inspect PTY session {session_id} for terminal {terminal_id}");
        return false;
    };
    if !quiesced {
        signal_tracked_processes(&members, libc::SIGCONT, &context);
        log::error!("PTY session {session_id} for terminal {terminal_id} did not quiesce");
        return false;
    }

    signal_tracked_processes(&members, libc::SIGKILL, &context);
    match await_killed_exit(&context, || tracked_process_session_members(session_id)) {
        Some(survivors) if survivors.is_empty() => true,
        Some(survivors) => {
            signal_tracked_processes(&survivors, libc::SIGCONT, &context);
            log::error!(
                "PTY session {session_id} for terminal {terminal_id} retained {} process(es)",
                survivors.len()
            );
            false
        }
        None => {
            signal_tracked_processes(&members, libc::SIGCONT, &context);
            log::error!("Could not verify PTY session {session_id} for terminal {terminal_id}");
            false
        }
    }
}

/// How long a process tree may keep spawning before its teardown gives up
/// stopping it.
#[cfg(unix)]
const TEARDOWN_QUIESCE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);

/// How long SIGKILLed processes may take to exit before the teardown counts as
/// unverified. A large tree (an agent with its tools) needs far longer than one
/// short sleep.
#[cfg(unix)]
const TEARDOWN_EXIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// 10 ms, doubling up to 200 ms.
#[cfg(unix)]
fn teardown_poll_delay(attempt: u32) -> std::time::Duration {
    std::time::Duration::from_millis(10u64 << attempt.min(5))
        .min(std::time::Duration::from_millis(200))
}

/// SIGSTOPs every process `snapshot` reports, in its order, until two polls in
/// a row find none new or `TEARDOWN_QUIESCE_TIMEOUT` passes. Returns the stopped
/// processes and whether the tree quiesced; `None` (after resuming them) when
/// a snapshot fails.
#[cfg(unix)]
fn freeze_process_tree(
    context: &str,
    mut snapshot: impl FnMut() -> Option<Vec<TrackedProcess>>,
) -> Option<(Vec<TrackedProcess>, bool)> {
    let mut stopped = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut stable_snapshots = 0;
    let deadline = std::time::Instant::now() + TEARDOWN_QUIESCE_TIMEOUT;
    for attempt in 0u32.. {
        let Some(processes) = snapshot() else {
            signal_tracked_processes(&stopped, libc::SIGCONT, context);
            return None;
        };
        let newly_seen = processes
            .into_iter()
            .filter(|process| seen.insert(*process))
            .collect::<Vec<_>>();
        if newly_seen.is_empty() {
            stable_snapshots += 1;
            if stable_snapshots == 2 {
                return Some((stopped, true));
            }
        } else {
            stable_snapshots = 0;
            signal_tracked_processes(&newly_seen, libc::SIGSTOP, context);
            stopped.extend(newly_seen);
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(teardown_poll_delay(attempt));
    }
    Some((stopped, false))
}

/// Polls `survivors` with backoff until it reports none or
/// `TEARDOWN_EXIT_TIMEOUT` passes, and returns its last report. `None` when a
/// poll fails.
#[cfg(unix)]
fn await_killed_exit(
    context: &str,
    mut survivors: impl FnMut() -> Option<Vec<TrackedProcess>>,
) -> Option<Vec<TrackedProcess>> {
    let deadline = std::time::Instant::now() + TEARDOWN_EXIT_TIMEOUT;
    let mut attempt = 0;
    loop {
        std::thread::sleep(teardown_poll_delay(attempt));
        attempt += 1;
        let alive = survivors()?;
        if alive.is_empty() || std::time::Instant::now() >= deadline {
            return Some(alive);
        }
        // Kills whatever joined after the freeze; a repeat SIGKILL is a no-op.
        signal_tracked_processes(&alive, libc::SIGKILL, context);
    }
}

#[cfg(unix)]
fn dtach_socket_holders(socket_path: &std::path::PathBuf) -> Vec<i32> {
    let my_pid = std::process::id() as i32;
    crate::pty_manager::find_pids_for_unix_sockets(std::slice::from_ref(socket_path))
        .remove(socket_path)
        .unwrap_or_default()
        .into_iter()
        .map(|pid| pid as i32)
        .filter(|pid| *pid != my_pid)
        .collect()
}

#[cfg(unix)]
fn tracked_dtach_socket_holders(socket_path: &std::path::PathBuf) -> Vec<TrackedProcess> {
    let tracked: Vec<TrackedProcess> = dtach_socket_holders(socket_path)
        .into_iter()
        .filter_map(tracked_process)
        .collect();
    let current: std::collections::HashSet<i32> =
        dtach_socket_holders(socket_path).into_iter().collect();
    tracked
        .into_iter()
        .filter(|process| current.contains(&process.pid) && same_process_is_alive(*process))
        .collect()
}

#[cfg(unix)]
fn dtach_socket_is_definitively_dead(socket_path: &std::path::Path) -> bool {
    match std::os::unix::net::UnixStream::connect(socket_path) {
        Ok(_) => false,
        Err(error) => matches!(
            error.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
        ),
    }
}

#[cfg(unix)]
fn terminate_dtach_process_tree(socket_path: &std::path::PathBuf, session_name: &str) -> bool {
    let mut holders = tracked_dtach_socket_holders(socket_path);
    if holders.is_empty() {
        if dtach_socket_is_definitively_dead(socket_path) {
            return true;
        }
        log::warn!(
            "Refusing to unlink live dtach session {session_name}: no socket holder PID was discoverable"
        );
        return false;
    }

    // Freeze verified holders first. Besides pinning their PID identities, this
    // keeps the dtach master as a stable parentage anchor while descendants are
    // discovered and frozen below.
    signal_tracked_processes(&holders, libc::SIGSTOP, session_name);
    let stopped_holders = holders.clone();
    std::thread::sleep(std::time::Duration::from_millis(10));
    let confirmed_holders: std::collections::HashSet<TrackedProcess> =
        tracked_dtach_socket_holders(socket_path)
            .into_iter()
            .collect();
    holders.retain(|holder| confirmed_holders.contains(holder));
    if holders.is_empty() {
        signal_tracked_processes(&stopped_holders, libc::SIGCONT, session_name);
        return dtach_socket_is_definitively_dead(socket_path);
    }

    // dtach exits on SIGTERM without forwarding it to the child PTY process
    // group. Iteratively freeze descendants parent-first until two snapshots are
    // stable. Once every anchored process is SIGSTOPed, none can fork during the
    // destructive pass and the socket remains a durable retry handle on failure.
    let (descendants, quiesced) = freeze_process_tree(session_name, || {
        // `tracked_descendants` is child-first; reverse it so spawning parents
        // are stopped before their children.
        let mut snapshot = tracked_descendants(&holders);
        snapshot.reverse();
        Some(snapshot)
    })
    .unwrap_or_default();

    if !quiesced {
        signal_tracked_processes(&descendants, libc::SIGCONT, session_name);
        signal_tracked_processes(&stopped_holders, libc::SIGCONT, session_name);
        log::error!(
            "Dtach session {session_name} descendant tree did not quiesce; preserving {:?} for retry",
            socket_path
        );
        return false;
    }

    signal_tracked_processes(&descendants, libc::SIGKILL, session_name);
    let surviving_descendants = await_killed_exit(session_name, || {
        Some(
            descendants
                .iter()
                .copied()
                .filter(|process| same_process_is_alive(*process))
                .collect(),
        )
    })
    // A failed poll proves nothing: keep the socket as the retry handle.
    .map_or(descendants.len().max(1), |survivors| survivors.len());
    if surviving_descendants > 0 {
        signal_tracked_processes(&descendants, libc::SIGCONT, session_name);
        signal_tracked_processes(&stopped_holders, libc::SIGCONT, session_name);
        log::error!(
            "Dtach session {session_name} still has {surviving_descendants} live descendant(s); preserving {:?} for retry",
            socket_path
        );
        return false;
    }

    // SIGTERM is queued while holders are stopped; SIGCONT lets dtach run its
    // normal exit/unlink path. Escalate only freshly revalidated survivors.
    signal_tracked_processes(&stopped_holders, libc::SIGTERM, session_name);
    signal_tracked_processes(&stopped_holders, libc::SIGCONT, session_name);
    std::thread::sleep(std::time::Duration::from_millis(50));

    let surviving_holders = tracked_dtach_socket_holders(socket_path);
    if !surviving_holders.is_empty() {
        signal_tracked_processes(&surviving_holders, libc::SIGKILL, session_name);
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    let terminated = dtach_socket_holders(socket_path).is_empty()
        && dtach_socket_is_definitively_dead(socket_path);
    if !terminated {
        log::error!(
            "Dtach session {session_name} is still live after teardown; preserving {:?} for retry",
            socket_path
        );
    }
    terminated
}

/// Minimum age before a `tm-*.sock` file is a GC candidate. A socket created
/// just before this scan may not yet appear in the process/socket snapshot, so
/// treat recent files as live.
#[cfg(unix)]
const DTACH_SOCKET_GC_MIN_AGE: std::time::Duration = std::time::Duration::from_secs(60);

/// Whether a filename matches the dtach/tmux socket naming scheme (`tm-*.sock`).
/// Pure so it's unit-testable. The dtach GC runs in the daemon's own process and
/// scans the shared runtime dir, which also holds the daemon's control socket
/// (`<16hex>.sock`) — this filter keeps GC from ever considering those.
#[cfg(unix)]
fn is_stale_gc_candidate(name: &str) -> bool {
    name.starts_with(SESSION_NAME_PREFIX) && name.ends_with(".sock")
}

/// Whether a socket that old is too fresh to GC (see `DTACH_SOCKET_GC_MIN_AGE`).
/// Pure so the age threshold is unit-testable independent of filesystem mtime.
#[cfg(unix)]
fn is_too_fresh_to_gc(age: std::time::Duration) -> bool {
    age < DTACH_SOCKET_GC_MIN_AGE
}

/// Age of a socket file from its mtime. `None` when the file is gone/unreadable;
/// a future mtime (clock skew) reads as "just now" so it's treated as fresh.
#[cfg(unix)]
fn socket_age(path: &std::path::Path) -> Option<std::time::Duration> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(modified.elapsed().unwrap_or(std::time::Duration::ZERO))
}

#[cfg(unix)]
fn dtach_session_name_from_path(path: &std::path::Path) -> Option<String> {
    let file_name = path.file_name()?.to_str()?;
    is_stale_gc_candidate(file_name)
        .then(|| file_name.strip_suffix(".sock").map(str::to_owned))
        .flatten()
}

/// The sockets among `socket_paths` whose session the workspace does not
/// retain, as `(session name, socket path)` sorted by name.
#[cfg(unix)]
fn orphaned_dtach_sockets<'a>(
    socket_paths: impl IntoIterator<Item = &'a std::path::PathBuf>,
    retained_session_names: &std::collections::HashSet<String>,
) -> Vec<(String, std::path::PathBuf)> {
    let mut orphaned: Vec<(String, std::path::PathBuf)> = socket_paths
        .into_iter()
        .filter_map(|path| dtach_session_name_from_path(path).map(|name| (name, path.clone())))
        .filter(|(name, _)| !retained_session_names.contains(name))
        .collect();
    orphaned.sort();
    orphaned.dedup_by(|a, b| a.0 == b.0);
    orphaned
}

/// An owner tag (`tm-*.owner`) with no socket beside it, old enough that it is
/// not a tag written just before its dtach creates the socket.
#[cfg(unix)]
fn is_orphaned_owner_tag(path: &std::path::Path) -> bool {
    let is_tag = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with(SESSION_NAME_PREFIX) && name.ends_with(".owner"));
    is_tag
        && std::fs::symlink_metadata(path.with_extension("sock"))
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        && std::fs::symlink_metadata(path)
            .and_then(|meta| meta.modified())
            .is_ok_and(|modified| {
                !is_too_fresh_to_gc(modified.elapsed().unwrap_or(std::time::Duration::ZERO))
            })
}

/// Whether a filename is a daemon control socket (`<16 hex>.sock`), the shape
/// produced by `okena_remote_server::local::default_unix_socket_path`. Those
/// live alongside `tm-*.sock` in the runtime dir and identify a daemon that
/// shares this socket pool.
#[cfg(unix)]
fn is_daemon_control_socket(name: &str) -> bool {
    name.strip_suffix(".sock")
        .is_some_and(|key| key.len() == 16 && key.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The first control socket held by a process other than us — i.e. a daemon
/// whose sessions we do not own. Pure so the PID filtering is unit-testable.
#[cfg(unix)]
fn foreign_control_socket<'a>(
    control_sockets: &'a [std::path::PathBuf],
    holders: &std::collections::HashMap<std::path::PathBuf, Vec<u32>>,
    my_pid: u32,
) -> Option<&'a std::path::PathBuf> {
    control_sockets.iter().find(|path| {
        holders
            .get(*path)
            .is_some_and(|pids| pids.iter().any(|pid| *pid != my_pid))
    })
}

/// Find a live foreign daemon sharing this machine's dtach socket pool.
///
/// The pool is keyed by `XDG_RUNTIME_DIR` + profile id only, so an instance
/// started with a different `XDG_CONFIG_HOME` — an E2E harness, a second
/// checkout — lands in the same directory while its workspace knows none of the
/// sessions already there. The single-writer lock guarding reconciliation is
/// scoped to the *config* dir, so that instance holds its own lock and believes
/// it owns the pool. Control sockets left by a crashed daemon have no holder and
/// are correctly ignored. Scans the base dir because control sockets for every
/// profile live there, while `tm-*.sock` for named profiles are nested below it.
#[cfg(unix)]
fn live_foreign_daemon() -> Option<std::path::PathBuf> {
    let dir = dtach_socket_base_dir();
    let control_sockets: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_daemon_control_socket)
        })
        .collect();
    if control_sockets.is_empty() {
        return None;
    }
    let holders = crate::pty_manager::find_pids_for_unix_sockets(&control_sockets);
    foreign_control_socket(&control_sockets, &holders, std::process::id()).cloned()
}

/// What a reconciliation pass over one dtach pool did with the sessions its
/// workspace does not know, by session name.
#[cfg(unix)]
#[derive(Debug, Default, PartialEq, Eq)]
struct PoolReconcile {
    /// Ours and unattached: torn down.
    killed: Vec<String>,
    /// Tagged by another daemon (running or not): never ours to kill.
    foreign: Vec<String>,
    /// Untagged while another daemon is live on the pool: could be its.
    untagged_kept: Vec<String>,
    /// A live client is attached.
    attached: Vec<String>,
    /// The process table could not be read to look for attached clients.
    unprobed: Vec<String>,
}

/// Reconcile one pool directory. Pure apart from the filesystem, with the
/// legacy-daemon probe, the attachment probe and the kill injected so tests
/// never touch a real session.
///
/// `owned_sessions` maps each session a workspace holds to the owner tag of
/// that workspace's profile (`None` when it has none to write); it is also the
/// retained set.
///
/// While no other daemon is live, every untagged session in `owned_sessions` is
/// tagged first: the daemon spawns panes lazily, so a pane of a project nobody
/// has opened since the upgrade would otherwise stay untagged, and fair game
/// for any other daemon, indefinitely. With another daemon live this is not
/// done, because a workspace copied from that daemon's (a seeded sandbox)
/// would otherwise claim its sessions.
///
/// Then a session no workspace retains is killed only when it is ours: its
/// owner tag is one `identity` claims, or it has no tag (it predates tags) and
/// no other daemon is live. Even then a session with a live client attached is
/// kept.
#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
fn reconcile_dtach_pool(
    dir: &std::path::Path,
    lease: &crate::dtach_pool::DtachPoolLease,
    identity: Option<&crate::dtach_pool::OwnerIdentity>,
    owned_sessions: &std::collections::HashMap<String, Option<String>>,
    legacy_daemon_live: impl FnOnce() -> bool,
    attached_sockets: impl FnOnce(
        &[std::path::PathBuf],
    ) -> Option<std::collections::HashSet<std::path::PathBuf>>,
    mut kill: impl FnMut(&str),
) -> PoolReconcile {
    use crate::dtach_pool::{SessionOwner, claim_session, session_owner};
    let mut report = PoolReconcile::default();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return report;
    };
    let socket_paths: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_stale_gc_candidate)
        })
        .collect();

    let mut legacy_daemon_live = Some(legacy_daemon_live);
    let mut other_daemon_live_cache = None;
    let mut other_daemon_live = || {
        *other_daemon_live_cache.get_or_insert_with(|| {
            !lease.live_peers().is_empty() || legacy_daemon_live.take().is_some_and(|probe| probe())
        })
    };

    let untagged_owned = socket_paths.iter().filter_map(|path| {
        let tag = owned_sessions
            .get(&dtach_session_name_from_path(path)?)?
            .as_deref()?;
        (session_owner(path, identity) == SessionOwner::Untagged).then_some((path, tag))
    });
    let untagged_owned: Vec<_> = untagged_owned.collect();
    if !untagged_owned.is_empty() && !other_daemon_live() {
        for (path, tag) in untagged_owned {
            claim_session(path, tag);
        }
    }

    // A recently-created socket may belong to a terminal added after the
    // caller's last disk snapshot. Reconciliation never destroys it.
    let aged = socket_paths
        .iter()
        .filter(|path| socket_age(path).is_some_and(|age| !is_too_fresh_to_gc(age)));
    let retained_session_names: std::collections::HashSet<String> =
        owned_sessions.keys().cloned().collect();

    let mut candidates = Vec::new();
    for (session_name, path) in orphaned_dtach_sockets(aged, &retained_session_names) {
        match session_owner(&path, identity) {
            SessionOwner::Us => candidates.push((session_name, path)),
            SessionOwner::Other => report.foreign.push(session_name),
            SessionOwner::Untagged => {
                if other_daemon_live() {
                    report.untagged_kept.push(session_name);
                } else {
                    candidates.push((session_name, path));
                }
            }
        }
    }
    if candidates.is_empty() {
        return report;
    }

    let candidate_paths: Vec<std::path::PathBuf> =
        candidates.iter().map(|(_, path)| path.clone()).collect();
    let Some(attached_paths) = attached_sockets(&candidate_paths) else {
        report.unprobed = candidates.into_iter().map(|(name, _)| name).collect();
        return report;
    };
    for (session_name, path) in candidates {
        if attached_paths.contains(&path) {
            report.attached.push(session_name);
        } else {
            kill(&session_name);
            report.killed.push(session_name);
        }
    }
    report
}

/// Reconcile live dtach sessions against the workspace that owns this profile.
/// Sessions absent from authoritative state are leftovers from an interrupted or
/// incomplete close and must not survive another daemon start.
///
/// The pool is shared by every daemon of this user (see `crate::dtach_pool`),
/// so "absent from our workspace" can also mean "another daemon's", even when
/// that daemon is not running right now. Only sessions this daemon owns are
/// killed; see [`reconcile_dtach_pool`]. `lease` is this daemon's own, held
/// for its lifetime.
///
/// `terminal_owners` maps a profile id to the terminals its workspace holds:
/// this daemon's own profile, plus any other profile whose sessions share this
/// pool directory. Every one of them is retained.
#[cfg(unix)]
pub fn reconcile_dtach_sessions(
    lease: &crate::dtach_pool::DtachPoolLease,
    terminal_owners: &std::collections::HashMap<String, std::collections::HashSet<String>>,
) {
    // Always reconcile dtach artifacts, even when the newly selected backend is
    // tmux/screen/none or Auto now resolves differently.
    let backend = ResolvedBackend::Dtach;
    let dir = get_dtach_socket_dir();
    let identity = crate::dtach_pool::OwnerIdentity::current();
    // Without a profile there is no tag to write; those are only retained.
    let mut owned_sessions = std::collections::HashMap::new();
    for (profile_id, terminal_ids) in terminal_owners {
        let tag = crate::dtach_pool::OwnerIdentity::for_profile(profile_id)
            .map(|owner| owner.tag().to_owned());
        for terminal_id in terminal_ids {
            owned_sessions.insert(backend.session_name(terminal_id), tag.clone());
        }
    }
    let report = reconcile_dtach_pool(
        &dir,
        lease,
        identity.as_ref(),
        &owned_sessions,
        // Daemons from before pool leases hold none: look for their control
        // socket in the pool (Linux) and for their process (everywhere).
        || live_foreign_daemon().is_some() || crate::dtach_pool::other_daemon_process_live(),
        crate::dtach_pool::attached_dtach_sockets,
        |session_name| {
            backend.kill_session(session_name);
        },
    );
    let kept = [
        (
            &report.foreign,
            "they belong to another Okena config dir or profile",
        ),
        (
            &report.untagged_kept,
            "they predate owner tags and another Okena daemon is live on this pool",
        ),
        (&report.attached, "a live client is attached"),
        (
            &report.unprobed,
            "the process table could not be read to look for attached clients",
        ),
    ];
    for (sessions, reason) in kept {
        if !sessions.is_empty() {
            log::info!(
                "Kept {} dtach session(s) unknown to this workspace in {dir:?}, {reason}: {}",
                sessions.len(),
                sessions.join(", ")
            );
        }
    }
    if !report.killed.is_empty() {
        log::info!(
            "Reconciled {} orphaned dtach session(s) in {dir:?}",
            report.killed.len()
        );
    }
}

#[cfg(not(unix))]
pub fn reconcile_dtach_sessions(
    _lease: &crate::dtach_pool::DtachPoolLease,
    _terminal_owners: &std::collections::HashMap<String, std::collections::HashSet<String>>,
) {
}

/// Tear down every persistent dtach session in a stopped profile before its
/// authoritative profile directory is deleted.
#[cfg(unix)]
pub fn reap_dtach_profile_sessions(profile_id: &str) -> std::io::Result<usize> {
    let dir = okena_core::profiles::dtach_socket_dir_for_profile(profile_id);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    // The pool dir of profile `work` is shared with any other config dir's
    // `work`. Their sessions are left running, which makes the caller refuse
    // the deletion instead of tearing down another config dir's panes.
    let identity = crate::dtach_pool::OwnerIdentity::for_profile(profile_id);
    let mut reaped = 0;
    for path in entries.flatten().map(|entry| entry.path()) {
        let Some(session_name) = dtach_session_name_from_path(&path) else {
            continue;
        };
        if crate::dtach_pool::session_owner(&path, identity.as_ref())
            == crate::dtach_pool::SessionOwner::Other
        {
            log::warn!(
                "Not reaping dtach session {session_name}: it belongs to another Okena config dir"
            );
            continue;
        }
        if !terminate_dtach_process_tree(&path, &session_name) {
            return Err(std::io::Error::other(format!(
                "persistent terminal session {session_name} did not terminate"
            )));
        }
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(dtach_mode_state_path(&path));
        let _ = std::fs::remove_file(crate::dtach_pool::owner_tag_path(&path));
        reaped += 1;
    }
    Ok(reaped)
}

#[cfg(not(unix))]
pub fn reap_dtach_profile_sessions(_profile_id: &str) -> std::io::Result<usize> {
    Ok(0)
}

/// Remove dtach socket files whose dtach process is no longer running.
/// Called once at startup to clean up after crashes or ungraceful exits.
///
/// Only `tm-*.sock` files (our own session sockets) are ever candidates — the
/// daemon control socket living in the same dir is off-limits (see
/// `is_stale_gc_candidate`) — and recently-created sockets are skipped to avoid
/// a TOCTOU delete of a socket not yet in the `/proc` snapshot.
#[cfg(unix)]
pub fn cleanup_stale_dtach_sockets() {
    let dir = get_dtach_socket_dir();
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(_) => return, // dir doesn't exist yet — nothing to clean
    };

    let socket_paths: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(is_stale_gc_candidate)
        })
        // TOCTOU guard: skip freshly-created sockets that may not be in the
        // upcoming /proc snapshot yet.
        .filter(|p| !socket_age(p).is_some_and(is_too_fresh_to_gc))
        .collect();

    // One /proc socket scan for every socket at once, instead of an `lsof -t`
    // spawn (~1s each) per file.
    let holders = crate::pty_manager::find_pids_for_unix_sockets(&socket_paths);

    let mut removed = 0;
    for path in &socket_paths {
        let has_listener = holders.get(path).map(|v| !v.is_empty()).unwrap_or(false);
        if !has_listener && dtach_socket_is_definitively_dead(path) {
            let _ = std::fs::remove_file(path);
            let _ = std::fs::remove_file(dtach_mode_state_path(path));
            let _ = std::fs::remove_file(crate::dtach_pool::owner_tag_path(path));
            removed += 1;
        }
    }

    // Owner tags whose session is gone without a daemon noticing (dtach
    // exited on its own while nobody tracked it).
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for path in entries.flatten().map(|entry| entry.path()) {
            if is_orphaned_owner_tag(&path) {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    if removed > 0 {
        log::info!(
            "Cleaned up {} stale dtach socket(s) from {:?}",
            removed,
            dir
        );
    }
}

/// Resolve a session backend for a specific WSL distro.
/// Runs `wsl.exe -d <distro> -- sh -c "command -v <tool>"` to check availability.
/// Results are cached per (distro, preference) pair so detection runs at most once.
#[cfg(windows)]
pub fn resolve_for_wsl(distro: Option<&str>, preference: SessionBackend) -> ResolvedBackend {
    use std::sync::LazyLock;

    type BackendCache = Mutex<HashMap<(Option<String>, SessionBackend), ResolvedBackend>>;
    static CACHE: LazyLock<BackendCache> = LazyLock::new(|| Mutex::new(HashMap::new()));

    let key = (distro.map(|s| s.to_string()), preference);
    let cache = CACHE.lock().unwrap_or_else(|poisoned| {
        log::warn!("WSL backend cache mutex was poisoned, recovering");
        poisoned.into_inner()
    });
    if let Some(cached) = cache.get(&key) {
        return *cached;
    }
    drop(cache);

    let result =
        resolve_wsl_backend_with_probe(preference, |tool| is_wsl_tool_available(distro, tool));

    CACHE
        .lock()
        .unwrap_or_else(|poisoned| {
            log::warn!("WSL backend cache mutex was poisoned, recovering");
            poisoned.into_inner()
        })
        .insert(key, result);
    result
}

#[cfg(windows)]
fn resolve_wsl_backend_with_probe(
    preference: SessionBackend,
    mut available: impl FnMut(&str) -> bool,
) -> ResolvedBackend {
    match preference {
        SessionBackend::None => ResolvedBackend::None,
        SessionBackend::Tmux => {
            if available("tmux") {
                ResolvedBackend::Tmux
            } else {
                log::warn!("tmux requested but not available in WSL, falling back to none");
                ResolvedBackend::None
            }
        }
        SessionBackend::Screen => {
            if available("screen") {
                ResolvedBackend::Screen
            } else {
                log::warn!("screen requested but not available in WSL, falling back to none");
                ResolvedBackend::None
            }
        }
        SessionBackend::Dtach => {
            if wsl_dtach_available(&mut available) {
                ResolvedBackend::Dtach
            } else {
                log::warn!(
                    "dtach requested but its WSL teardown tools are unavailable, falling back to none"
                );
                ResolvedBackend::None
            }
        }
        SessionBackend::Psmux => {
            // psmux is a host-Windows backend; WSL terminals need a Unix tool inside the
            // distro. Pick the best available there instead of refusing persistence.
            if wsl_dtach_available(&mut available) {
                log::info!("psmux requested but inside WSL — using dtach instead");
                ResolvedBackend::Dtach
            } else if available("tmux") {
                log::info!("psmux requested but inside WSL — using tmux instead");
                ResolvedBackend::Tmux
            } else if available("screen") {
                log::info!("psmux requested but inside WSL — using screen instead");
                ResolvedBackend::Screen
            } else {
                log::warn!(
                    "psmux requested but no session tool available in WSL, falling back to none"
                );
                ResolvedBackend::None
            }
        }
        SessionBackend::Auto => {
            if wsl_dtach_available(&mut available) {
                log::info!("Auto-detected dtach in WSL for session persistence");
                ResolvedBackend::Dtach
            } else if available("tmux") {
                log::info!("Auto-detected tmux in WSL for session persistence");
                ResolvedBackend::Tmux
            } else if available("screen") {
                log::info!("Auto-detected screen in WSL for session persistence");
                ResolvedBackend::Screen
            } else {
                log::info!("No session backend available in WSL");
                ResolvedBackend::None
            }
        }
    }
}

#[cfg(windows)]
fn wsl_dtach_available(available: &mut impl FnMut(&str) -> bool) -> bool {
    available("dtach") && available("lsof") && available("xargs")
}

/// Check if a tool is available inside a WSL distro using `command -v`.
#[cfg(windows)]
fn is_wsl_tool_available(distro: Option<&str>, tool: &str) -> bool {
    let mut cmd = crate::process::command("wsl.exe");
    if let Some(d) = distro {
        cmd.args(["-d", d]);
    }
    cmd.args([
        "--",
        "sh",
        "-c",
        &format!("command -v {}", shell_escape(tool)),
    ]);
    crate::process::safe_output(&mut cmd)
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// WSL-native socket directory for dtach sessions (lives inside WSL, not on Windows host).
/// Uses a fixed path since we can't read XDG_RUNTIME_DIR from outside WSL.
#[cfg(windows)]
const WSL_DTACH_SOCKET_DIR: &str = "/tmp/okena-dtach";

/// Get the WSL-native socket path for a dtach session.
#[cfg(windows)]
fn get_wsl_dtach_socket_path(session_name: &str) -> String {
    format!("{}/{}.sock", WSL_DTACH_SOCKET_DIR, session_name)
}

/// The verified tree teardown of [`terminate_dtach_process_tree`], expressed in
/// POSIX `sh` so it can run inside WSL in one round trip.
///
/// Expects `SOCK` (the dtach socket) and a `holders` function printing the live
/// socket-holder PIDs. Freezes the holders and their descendants, kills the
/// descendants before the master, verifies both, and unlinks the socket only
/// after that. Exits non-zero with the socket intact when anything survives, so
/// a leaked tree stays discoverable for a retry.
///
/// A zombie counts as dead: a killed descendant is not reaped until its stopped
/// dtach parent resumes. `lsof` is a hard requirement of the WSL dtach backend
/// (see `wsl_dtach_available`), so an empty holder list means nothing holds the
/// socket — that is what stands in for the native `connect` probe.
#[allow(dead_code)]
const WSL_DTACH_TEARDOWN_ALGORITHM: &str = r#"
set -u
snooze() { sleep 0.05 2>/dev/null || sleep 1; }
# "<pid>:<starttime>" for a live process; empty when it is gone or a zombie.
# starttime pins PID identity so a recycled number is never signalled.
marker() {
  __pid=$1
  read -r __stat 2>/dev/null < /proc/"$__pid"/stat || return 0
  set -- ${__stat##*") "}
  [ "${1:-Z}" = Z ] && return 0
  printf '%s:%s' "$__pid" "${20:-}"
}
children_of() {
  __parents=" $* "
  for __proc in /proc/[0-9]*; do
    read -r __stat 2>/dev/null < "$__proc/stat" || continue
    __child=${__proc#/proc/}
    set -- ${__stat##*") "}
    case $__parents in *" ${2:-0} "*) printf '%s\n' "$__child" ;; esac
  done
}
resume_all() {
  for __m in $descendants; do kill -CONT "${__m%%:*}" 2>/dev/null; done
  for __p in $live; do kill -CONT "$__p" 2>/dev/null; done
}

frozen=
for pid in $(holders); do
  m=$(marker "$pid")
  [ -n "$m" ] || continue
  kill -STOP "$pid" 2>/dev/null
  frozen="$frozen $m"
done
snooze
live=
for m in $frozen; do
  [ "$(marker "${m%%:*}")" = "$m" ] || continue
  live="$live ${m%%:*}"
done
if [ -z "$live" ]; then
  [ -z "$(holders)" ] || exit 1
  rm -f "$SOCK" || exit 1
  exit 0
fi

# Freeze the descendant tree parent-first until two snapshots are stable. Once
# every anchored process is stopped, none can fork during the destructive pass.
descendants=
seen=" $live "
stable=0
round=0
while [ "$round" -lt 8 ]; do
  round=$((round + 1))
  parents=$live
  for m in $descendants; do parents="$parents ${m%%:*}"; done
  fresh=
  for pid in $(children_of $parents); do
    case "$seen" in *" $pid "*) continue ;; esac
    seen="$seen$pid "
    m=$(marker "$pid")
    [ -n "$m" ] || continue
    kill -STOP "$pid" 2>/dev/null
    fresh="$fresh $m"
  done
  if [ -z "$fresh" ]; then
    stable=$((stable + 1))
    if [ "$stable" -ge 2 ]; then break; fi
  else
    stable=0
    descendants="$descendants$fresh"
  fi
  snooze
done
if [ "$stable" -lt 2 ]; then
  resume_all
  exit 1
fi

for m in $descendants; do kill -KILL "${m%%:*}" 2>/dev/null; done
snooze
survivors=
for m in $descendants; do
  [ "$(marker "${m%%:*}")" = "$m" ] && survivors="$survivors ${m%%:*}"
done
if [ -n "$survivors" ]; then
  resume_all
  exit 1
fi

# SIGTERM is queued while the holders are stopped; SIGCONT lets dtach run its
# normal exit path. Escalate only what still holds the socket afterwards.
for pid in $live; do kill -TERM "$pid" 2>/dev/null; done
for pid in $live; do kill -CONT "$pid" 2>/dev/null; done
snooze
remaining=$(holders)
if [ -n "$remaining" ]; then
  for pid in $remaining; do kill -KILL "$pid" 2>/dev/null; done
  snooze
fi
[ -z "$(holders)" ] || exit 1
rm -f "$SOCK" || exit 1
exit 0
"#;

/// Bind [`WSL_DTACH_TEARDOWN_ALGORITHM`] to one socket and `lsof` holder lookup.
#[allow(dead_code)]
fn wsl_dtach_teardown_script(socket_path: &str) -> String {
    format!(
        "SOCK={}\nholders() {{ lsof -t \"$SOCK\" 2>/dev/null; }}\n{}",
        shell_escape(socket_path),
        WSL_DTACH_TEARDOWN_ALGORITHM
    )
}

impl ResolvedBackend {
    /// Build a session command wrapped through `wsl.exe` for running inside WSL.
    /// Returns `("wsl.exe", [args...])` or `None` for `ResolvedBackend::None`.
    ///
    /// Unlike `build_command()` (which runs on the host), this constructs commands
    /// that execute inside WSL. Key differences:
    /// - dtach socket paths use WSL-native `/tmp/` instead of Windows temp dir
    /// - Default shell uses `"$SHELL"` (resolved inside WSL) instead of host env var
    #[cfg(windows)]
    pub fn build_wsl_session_command(
        &self,
        distro: Option<&str>,
        session_name: &str,
        wsl_cwd: &str,
        command: Option<SessionCommand<'_>>,
        environment: &[(String, Option<String>)],
    ) -> Option<(String, Vec<String>)> {
        let inner_cmd = match self {
            // psmux runs on the Windows host, never inside WSL. resolve_for_wsl
            // never returns Psmux, so reaching this arm is a programming error.
            Self::None | Self::Psmux { .. } => return None,
            Self::Tmux => {
                // Tmux doesn't reference host paths or $SHELL, so delegate to build_command
                let (_program, inner_args) =
                    self.build_command_with_custom(session_name, wsl_cwd, command, environment)?;
                inner_args.last()?.to_string()
            }
            Self::Screen => screen_launch_script(
                WSL_SCREEN_RC_DIR,
                &screen_session_args(session_name, command),
            ),
            Self::Dtach => {
                // Build dtach command with WSL-native socket path and $SHELL
                // (can't delegate to build_command — it uses Windows temp dir and host $SHELL)
                let socket_path = get_wsl_dtach_socket_path(session_name);
                let program = match command {
                    Some(SessionCommand::ShellScript(cmd)) => {
                        format!("sh -c {}", shell_escape(cmd))
                    }
                    Some(SessionCommand::Program { program, args }) => {
                        let mut parts = Vec::with_capacity(args.len() + 1);
                        parts.push(shell_escape(program));
                        parts.extend(args.iter().map(|arg| shell_escape(arg)));
                        parts.join(" ")
                    }
                    // Use $SHELL (resolved inside WSL) — not shell_escape'd so it expands
                    None => "\"$SHELL\"".to_string(),
                };
                format!(
                    "mkdir -p {} && cd {} && exec dtach -A {} -E -r winch {}",
                    shell_escape(WSL_DTACH_SOCKET_DIR),
                    shell_escape(wsl_cwd),
                    shell_escape(&socket_path),
                    program
                )
            }
        };

        let mut args = Vec::new();
        if let Some(d) = distro {
            args.push("-d".to_string());
            args.push(d.to_string());
        }
        args.push("--".to_string());
        if !environment.is_empty() {
            args.push("env".to_string());
            for (key, value) in environment {
                match value {
                    Some(value) => args.push(format!("{key}={value}")),
                    None => {
                        args.push("-u".to_string());
                        args.push(key.clone());
                    }
                }
            }
        }
        args.extend(["sh".to_string(), "-c".to_string(), inner_cmd]);

        Some(("wsl.exe".to_string(), args))
    }
}

/// Kill a session backend running inside WSL.
///
/// `false` means a verified failure: the dtach tree did not terminate and its
/// socket was deliberately kept as a retry handle. Only the dtach path is
/// verified — tmux and screen keep their unverified kill and report `true`.
#[cfg(windows)]
pub fn kill_wsl_session(
    backend: ResolvedBackend,
    distro: Option<&str>,
    session_name: &str,
) -> bool {
    let kill_cmd = match backend {
        // Psmux is host-Windows only; resolve_for_wsl never returns it,
        // and kill_wsl_session is only called for WSL terminals.
        ResolvedBackend::None | ResolvedBackend::Psmux { .. } => return true,
        ResolvedBackend::Tmux => {
            format!("tmux kill-session -t {}", shell_escape(session_name))
        }
        ResolvedBackend::Screen => {
            format!("screen -S {} -X quit", shell_escape(session_name))
        }
        ResolvedBackend::Dtach => {
            wsl_dtach_teardown_script(&get_wsl_dtach_socket_path(session_name))
        }
    };

    let mut cmd = crate::process::command("wsl.exe");
    if let Some(d) = distro {
        cmd.args(["-d", d]);
    }
    cmd.args(["--", "sh", "-c", &kill_cmd]);
    let result = crate::process::safe_output(&mut cmd);
    // tmux and screen exit non-zero for a session that is merely already gone,
    // so only the dtach script's status is a verified answer.
    if backend != ResolvedBackend::Dtach {
        log::debug!("Killed WSL session {} ({:?})", session_name, backend);
        return true;
    }
    match result {
        Ok(output) if output.status.success() => {
            log::debug!("Killed WSL dtach session {}", session_name);
            true
        }
        Ok(output) => {
            log::error!(
                "WSL dtach session {} did not terminate ({}); socket kept for retry: {}",
                session_name,
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
            false
        }
        Err(error) => {
            log::error!(
                "WSL dtach session {} teardown could not run: {}",
                session_name,
                error
            );
            false
        }
    }
}

/// Escape a string for safe use in shell commands
#[allow(dead_code)]
fn shell_escape(s: &str) -> String {
    // Wrap in single quotes and escape any existing single quotes
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// File name of the screenrc Okena generates in its runtime directory.
const SCREEN_RC_FILE_NAME: &str = "screenrc";

/// What Okena adds to screen's configuration. Without it screen switches the
/// outer terminal to the alternate screen, which keeps no history, so Okena had
/// no scrollback for the mouse wheel to scroll (issue #212). With `ti@:te@`
/// screen draws on the primary screen and scrolled-off lines reach Okena's history.
const SCREEN_RC_OKENA_SETTINGS: &str = "termcapinfo * ti@:te@";

/// WSL runtime directory for the generated screenrc, as a shell word expanded
/// inside the distro. Unlike the shared `/tmp` dtach dir, this stays per-user,
/// because a planted screenrc could run commands.
#[cfg(windows)]
const WSL_SCREEN_RC_DIR: &str = "\"${XDG_RUNTIME_DIR:-$HOME/.cache}/okena\"";

/// Arguments that attach to `session_name`, or create it running `command`.
/// `-D -R` reattaches if the session exists (detaching other displays) and
/// creates it otherwise.
fn screen_session_args(session_name: &str, command: Option<SessionCommand<'_>>) -> Vec<String> {
    let mut args = vec!["-D".to_string(), "-R".to_string(), session_name.to_string()];
    match command {
        Some(SessionCommand::ShellScript(cmd)) => {
            args.push(user_shell());
            args.push("-ic".to_string());
            args.push(cmd.to_string());
        }
        Some(SessionCommand::Program {
            program,
            args: command_args,
        }) => {
            args.push(program.to_string());
            args.extend(command_args.iter().cloned());
        }
        None => {}
    }
    args
}

/// `sh` script that writes Okena's screenrc into `rc_dir` (a shell word) and
/// execs `screen -c <rc> <screen_args>`.
///
/// `-c` replaces screen's user-rc lookup (`$SCREENRC`, else `~/.screenrc`), so
/// the generated file sources that same file when it is readable, and Okena's
/// settings come last to win. The system rc (`$SYSTEMSCREENRC` or
/// `/etc/screenrc`) is read with or without `-c`. The file is rewritten through
/// a rename on every launch, so concurrent launches never read a partial file.
/// If it cannot be written, screen starts without it rather than not at all.
fn screen_launch_script(rc_dir: &str, screen_args: &[String]) -> String {
    let screen_args = screen_args
        .iter()
        .map(|arg| shell_escape(arg))
        .collect::<Vec<_>>()
        .join(" ");
    let okena_settings = shell_escape(SCREEN_RC_OKENA_SETTINGS);
    // The `source` lines are written single-quoted on purpose: screen expands
    // `$SCREENRC` / `$HOME` itself, so no path needs escaping for screen's parser.
    format!(
        "dir={rc_dir}; rc=\"$dir/{SCREEN_RC_FILE_NAME}\"; tmp=\"$rc.$$\"; \
         if mkdir -p \"$dir\" && {{ \
         if [ -n \"${{SCREENRC-}}\" ]; then \
         if [ -r \"$SCREENRC\" ]; then echo 'source \"$SCREENRC\"'; fi; \
         elif [ -r \"$HOME/.screenrc\" ]; then echo 'source \"$HOME/.screenrc\"'; fi; \
         echo {okena_settings}; }} > \"$tmp\" && mv -f \"$tmp\" \"$rc\"; \
         then exec screen -c \"$rc\" {screen_args}; fi; \
         rm -f \"$tmp\"; exec screen {screen_args}"
    )
}

/// Get the socket directory for dtach sessions
#[allow(dead_code)]
fn profile_scoped_dtach_socket_dir(
    base: std::path::PathBuf,
    profile_id: Option<&str>,
) -> std::path::PathBuf {
    let Some(profile_id) = profile_id else {
        return base;
    };
    let safe = !profile_id.is_empty()
        && !profile_id.contains('/')
        && !profile_id.contains('\\')
        && !profile_id.contains("..")
        && !profile_id.contains('\0');
    if profile_id == "default" || !safe {
        base
    } else {
        base.join("profiles").join(profile_id)
    }
}

fn dtach_socket_base_dir() -> std::path::PathBuf {
    okena_core::profiles::dtach_socket_base_dir()
}

fn active_profile_id() -> Option<String> {
    okena_core::profiles::try_current()
        .map(|profile| profile.id.clone())
        .or_else(|| std::env::var("OKENA_PROFILE").ok())
}

/// Profile-scoped runtime directory for Okena's per-pane files (dtach sockets,
/// tty pointers, the generated screenrc). One directory per profile so two profiles never see each
/// other's panes.
pub(crate) fn okena_runtime_dir() -> std::path::PathBuf {
    get_dtach_socket_dir()
}

fn get_dtach_socket_dir() -> std::path::PathBuf {
    // Keep the default profile in the legacy root so existing sessions survive
    // the profile migration. Every named profile gets an isolated socket pool.
    profile_scoped_dtach_socket_dir(dtach_socket_base_dir(), active_profile_id().as_deref())
}

fn profile_dtach_socket_path(
    base: &std::path::Path,
    profile_id: Option<&str>,
    session_name: &str,
) -> std::path::PathBuf {
    let file_name = format!("{session_name}.sock");
    let scoped = profile_scoped_dtach_socket_dir(base.to_path_buf(), profile_id).join(&file_name);
    if scoped.exists() {
        return scoped;
    }

    let legacy = base.join(file_name);
    if scoped != legacy && legacy.exists() {
        legacy
    } else {
        scoped
    }
}

/// Get the socket path for a specific dtach session. A named profile first looks
/// in its isolated directory, then falls back to the pre-upgrade shared root so
/// retained legacy sessions remain attachable and closable. New sessions are
/// created in the isolated path once no legacy socket exists.
#[allow(dead_code)]
pub(crate) fn get_dtach_socket_path(session_name: &str) -> std::path::PathBuf {
    profile_dtach_socket_path(
        &dtach_socket_base_dir(),
        active_profile_id().as_deref(),
        session_name,
    )
}

fn dtach_mode_state_path(socket_path: &std::path::Path) -> std::path::PathBuf {
    socket_path.with_extension("modes")
}

/// Run before every dtach spawn or reattach: drop mode state left by a dead
/// session, and tag the session as this daemon's (see `crate::dtach_pool`).
#[cfg(unix)]
pub(crate) fn prepare_dtach_session(session_name: &str) {
    let socket_path = get_dtach_socket_path(session_name);
    if !socket_path.exists() {
        let _ = std::fs::remove_file(dtach_mode_state_path(&socket_path));
    }
    if let Some(identity) = crate::dtach_pool::OwnerIdentity::current() {
        crate::dtach_pool::claim_session(&socket_path, identity.tag());
    }
}

#[cfg(unix)]
pub(crate) fn load_dtach_mode_state(
    session_name: &str,
) -> Option<crate::terminal::TerminalModeState> {
    let socket_path = get_dtach_socket_path(session_name);
    if !socket_path.exists() {
        return None;
    }
    let encoded = std::fs::read_to_string(dtach_mode_state_path(&socket_path)).ok()?;
    crate::terminal::TerminalModeState::decode(&encoded)
}

#[cfg(unix)]
pub(crate) fn persist_dtach_mode_state(
    session_name: &str,
    modes: crate::terminal::TerminalModeState,
) {
    let socket_path = get_dtach_socket_path(session_name);
    if !socket_path.exists() {
        return;
    }
    if let Err(error) = std::fs::write(dtach_mode_state_path(&socket_path), modes.encode()) {
        log::warn!("failed to persist dtach terminal modes: {error}");
    }
}

/// Extract directory name from a path for use as window name
#[allow(dead_code)] // Used only on Unix for tmux window naming
fn extract_dir_name(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("terminal")
        .to_string()
}

/// Build a complete PATH for child processes (terminals and services).
///
/// Desktop entries and app bundles inherit a minimal PATH that misses
/// user-installed tools. We scan well-known directories directly instead
/// of spawning a shell, which is fragile (login vs interactive, .bash_profile
/// vs .bashrc, hangs, extra output, etc.).
#[cfg(not(windows))]
pub fn get_extended_path() -> String {
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    let current_path = std::env::var("PATH").unwrap_or_default();
    let home = match std::env::var("HOME") {
        Ok(h) => PathBuf::from(h),
        Err(_) => return current_path,
    };

    // Well-known user bin directories, checked in order.
    // Only existing directories are added.
    let candidates: Vec<PathBuf> = vec![
        // Rust / Cargo
        home.join(".cargo/bin"),
        // Bun
        home.join(".bun/bin"),
        // Deno
        home.join(".deno/bin"),
        // Go
        home.join("go/bin"),
        // pnpm
        home.join(".local/share/pnpm"),
        // fnm (fast node manager)
        home.join(".local/share/fnm"),
        // pip / pipx / user scripts
        home.join(".local/bin"),
        // user bin
        home.join("bin"),
        // Fly.io
        home.join(".fly/bin"),
        // Homebrew (macOS)
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/opt/homebrew/sbin"),
        // Manual installs / Homebrew on Intel
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/local/sbin"),
        // MacPorts
        PathBuf::from("/opt/local/bin"),
        // Snap (Linux)
        PathBuf::from("/snap/bin"),
    ];

    // Preserve insertion order, deduplicate via HashSet.
    // User dirs first, then inherited PATH entries.
    let mut result: Vec<String> = Vec::new();
    let mut seen = HashSet::new();

    let mut push = |s: String| {
        if seen.insert(s.clone()) {
            result.push(s);
        }
    };

    for dir in &candidates {
        if dir.is_dir()
            && let Some(s) = dir.to_str()
        {
            push(s.to_string());
        }
    }

    // Also resolve fnm's current Node version if fnm is installed
    resolve_fnm_path(&home, &mut result, &mut seen);

    // Source .cargo/env if it exists — it may define CARGO_HOME in a non-default location
    if let Some(extra) = source_cargo_env(&home) {
        let cargo_bin = Path::new(&extra).join("bin");
        if cargo_bin.is_dir()
            && let Some(s) = cargo_bin.to_str()
            && seen.insert(s.to_string())
        {
            result.push(s.to_string());
        }
    }

    // Append inherited PATH entries (keeps system paths at the end)
    for entry in current_path.split(':') {
        if !entry.is_empty() && seen.insert(entry.to_string()) {
            result.push(entry.to_string());
        }
    }

    log::info!("Extended PATH ({} entries)", result.len());
    result.join(":")
}

/// Try to find fnm's current Node bin directory.
#[cfg(not(windows))]
fn resolve_fnm_path(
    home: &std::path::Path,
    result: &mut Vec<String>,
    seen: &mut std::collections::HashSet<String>,
) {
    // fnm stores the active version in $FNM_MULTISHELL_PATH or we can run `fnm env`.
    // But to avoid spawning processes, check the default symlink location.
    let fnm_dir = home.join(".local/share/fnm");
    if !fnm_dir.is_dir() {
        return;
    }
    let fnm_canonical = match fnm_dir.canonicalize() {
        Ok(p) => p,
        Err(_) => return,
    };
    // fnm aliases: default → specific version
    let default_alias = fnm_dir.join("aliases/default");
    if let Ok(version) = std::fs::read_link(&default_alias)
        .or_else(|_| std::fs::read_to_string(&default_alias).map(std::path::PathBuf::from))
    {
        // version is either an absolute path or just a version string like "v22.14.0"
        let node_bin = if version.is_absolute() {
            version.join("installation/bin")
        } else {
            fnm_dir
                .join("node-versions")
                .join(version.to_string_lossy().trim())
                .join("installation/bin")
        };
        // Validate the resolved path stays within fnm directory to prevent symlink escape
        if let Ok(canonical_bin) = node_bin.canonicalize() {
            if !canonical_bin.starts_with(&fnm_canonical) {
                log::warn!(
                    "fnm alias points outside fnm directory, skipping: {:?}",
                    node_bin
                );
                return;
            }
            if let Some(s) = canonical_bin.to_str()
                && seen.insert(s.to_string())
            {
                result.push(s.to_string());
            }
        }
    }
}

/// Check if .cargo/env defines a custom CARGO_HOME.
#[cfg(not(windows))]
fn source_cargo_env(home: &std::path::Path) -> Option<String> {
    let env_file = home.join(".cargo/env");
    let content = std::fs::read_to_string(env_file).ok()?;
    // Look for: export CARGO_HOME="..." or CARGO_HOME="..."
    for line in content.lines() {
        let line = line.trim().strip_prefix("export ").unwrap_or(line.trim());
        if let Some(rest) = line.strip_prefix("CARGO_HOME=") {
            let val = rest.trim_matches('"').trim_matches('\'');
            if !val.is_empty() && val != "$HOME/.cargo" {
                return Some(val.replace("$HOME", &home.to_string_lossy()));
            }
        }
    }
    None
}

/// Check if dtach is available on the system
/// Always returns false on Windows as dtach is not natively available
fn is_dtach_available() -> bool {
    #[cfg(windows)]
    {
        false
    }

    #[cfg(target_os = "macos")]
    {
        crate::process::safe_output(
            crate::process::command("dtach")
                .arg("-v")
                .env("PATH", get_extended_path()),
        )
        // dtach -v exits with 0 and prints version
        .map(|o| o.status.success() || !o.stdout.is_empty() || !o.stderr.is_empty())
        .unwrap_or(false)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        crate::process::safe_output(crate::process::command("dtach").arg("-v"))
            // dtach -v exits with 0 and prints version
            .map(|o| o.status.success() || !o.stdout.is_empty() || !o.stderr.is_empty())
            .unwrap_or(false)
    }
}

/// Check if tmux is available on the system
/// Always returns false on Windows as tmux is not natively available
fn is_tmux_available() -> bool {
    #[cfg(windows)]
    {
        false
    }

    #[cfg(target_os = "macos")]
    {
        crate::process::safe_output(
            crate::process::command("tmux")
                .arg("-V")
                .env("PATH", get_extended_path()),
        )
        .map(|o| o.status.success())
        .unwrap_or(false)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        crate::process::safe_output(crate::process::command("tmux").arg("-V"))
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
}

#[cfg(windows)]
pub(crate) fn psmux_program() -> String {
    // Resolve the same executable for the version probe, PTY and teardown.
    // portable-pty otherwise searches the registry PATH instead of the
    // process PATH. An absolute program leaves the pane's environment intact.
    let exe = std::env::current_exe().ok();
    let path = std::env::var_os("PATH");
    exe.as_deref()
        .and_then(std::path::Path::parent)
        .map(std::path::Path::to_path_buf)
        .into_iter()
        .chain(path.iter().flat_map(std::env::split_paths))
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("psmux.exe"))
        .find(|candidate| candidate.is_file())
        .and_then(|candidate| candidate.into_os_string().into_string().ok())
        .unwrap_or_else(|| "psmux".to_owned())
}

/// Check if psmux is available on the system.
/// Only enabled on Windows — psmux's purpose is being a native Windows tmux
/// alternative, and the rest of okena's session-backend chain prefers dtach/tmux/screen
/// on Unix.
fn resolve_psmux_backend() -> Option<ResolvedBackend> {
    #[cfg(not(windows))]
    {
        None
    }

    #[cfg(windows)]
    {
        let output = session_backend_output("psmux", &["-V"]).ok()?;
        output.status.success().then(|| ResolvedBackend::Psmux {
            direct_argv: psmux_supports_direct_argv(&String::from_utf8_lossy(&output.stdout)),
        })
    }
}

#[cfg(any(windows, test))]
fn psmux_supports_direct_argv(version_output: &str) -> bool {
    // psmux 3.4.0 splits the command list before parsing `new-session`.
    // Older versions consume the trailing setup commands as part of `--` argv.
    version_output
        .lines()
        .find_map(|line| {
            let mut version = line
                .strip_prefix("psmux ")?
                .split_whitespace()
                .next()?
                .split('.');
            let major = version.next()?.parse::<u32>().ok()?;
            let minor = version.next()?.parse::<u32>().ok()?;
            Some((major, minor))
        })
        .is_some_and(|version| version >= (3, 4))
}

/// Check if screen is available on the system
/// Always returns false on Windows as screen is not natively available
fn is_screen_available() -> bool {
    #[cfg(windows)]
    {
        false
    }

    #[cfg(target_os = "macos")]
    {
        crate::process::safe_output(
            crate::process::command("screen")
                .arg("-v")
                .env("PATH", get_extended_path()),
        )
        .map(|o| o.status.success())
        .unwrap_or(false)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        crate::process::safe_output(crate::process::command("screen").arg("-v"))
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PSMUX: ResolvedBackend = ResolvedBackend::Psmux { direct_argv: true };

    #[test]
    fn launched_program_argv_puts_the_launcher_before_the_pane_program() {
        let launcher = || vec!["systemd-run".to_string(), "--".to_string()];
        let shell = user_shell();
        assert_eq!(
            ResolvedBackend::Dtach.launched_program_argv(launcher(), None),
            ["systemd-run", "--", shell.as_str()]
        );
        assert_eq!(
            ResolvedBackend::Tmux.launched_program_argv(launcher(), None),
            ["systemd-run", "--", shell.as_str(), "-l"]
        );
        assert_eq!(
            ResolvedBackend::Screen
                .launched_program_argv(launcher(), Some(SessionCommand::ShellScript("echo hi"))),
            ["systemd-run", "--", shell.as_str(), "-ic", "echo hi"]
        );
        let args = ["-c".to_string(), "x y".to_string()];
        assert_eq!(
            ResolvedBackend::Dtach.launched_program_argv(
                launcher(),
                Some(SessionCommand::Program {
                    program: "/bin/sh",
                    args: &args,
                })
            ),
            ["systemd-run", "--", "/bin/sh", "-c", "x y"]
        );
    }

    #[test]
    #[cfg(unix)]
    fn dtach_runs_a_scoped_program_inside_the_session() {
        let argv = ResolvedBackend::Dtach.launched_program_argv(
            vec![
                "/usr/bin/systemd-run".to_string(),
                "--user".to_string(),
                "--".to_string(),
            ],
            None,
        );
        let (program, args) = ResolvedBackend::Dtach
            .build_command_with_custom(
                "tm-scope",
                "/tmp",
                Some(SessionCommand::Program {
                    program: &argv[0],
                    args: &argv[1..],
                }),
                &[],
            )
            .expect("dtach command");
        assert_eq!(program, "sh");
        let script = &args[1];
        let dtach_at = script.find("exec dtach -A").expect("dtach");
        let launcher_at = script.find("/usr/bin/systemd-run").expect("launcher");
        assert!(
            dtach_at < launcher_at,
            "the scope must wrap the program, not dtach: {script}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn teardown_polls_back_off_to_200ms() {
        let delays = [0, 1, 4, 5, 40].map(|attempt| teardown_poll_delay(attempt).as_millis());
        assert_eq!(delays, [10, 20, 160, 200, 200]);
    }

    /// A PID no process has, so the re-SIGKILL between polls signals nothing.
    #[cfg(unix)]
    const GONE: TrackedProcess = TrackedProcess {
        pid: i32::MAX,
        start_marker: None,
    };

    #[cfg(unix)]
    #[test]
    fn a_killed_tree_that_exits_slowly_is_verified() {
        let mut polls = 0;
        let survivors = await_killed_exit("test", || {
            polls += 1;
            Some(if polls < 6 { vec![GONE] } else { Vec::new() })
        });
        assert_eq!(survivors, Some(Vec::new()));
        assert_eq!(polls, 6);
    }

    #[cfg(unix)]
    #[test]
    fn a_killed_tree_that_never_exits_fails_after_the_exit_timeout() {
        let started = std::time::Instant::now();
        let survivors = await_killed_exit("test", || Some(vec![GONE]));
        let elapsed = started.elapsed();
        assert_eq!(survivors, Some(vec![GONE]));
        assert!(
            elapsed >= TEARDOWN_EXIT_TIMEOUT,
            "gave up after {elapsed:?}"
        );
        assert!(elapsed < TEARDOWN_EXIT_TIMEOUT + std::time::Duration::from_secs(1));
    }

    /// A distinct process no one has, like [`GONE`].
    #[cfg(unix)]
    fn gone(n: u128) -> TrackedProcess {
        TrackedProcess {
            pid: i32::MAX,
            start_marker: Some(n),
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_tree_that_stops_growing_is_frozen() {
        let mut polls = 0;
        let frozen = freeze_process_tree("test", || {
            polls += 1;
            Some(if polls == 1 {
                vec![gone(1)]
            } else {
                vec![gone(1), gone(2)]
            })
        });
        assert_eq!(frozen, Some((vec![gone(1), gone(2)], true)));
        assert_eq!(polls, 4, "two polls in a row found nothing new");
    }

    #[cfg(unix)]
    #[test]
    fn a_tree_that_keeps_growing_is_not_frozen() {
        let started = std::time::Instant::now();
        let mut polls = 0;
        let frozen = freeze_process_tree("test", || {
            polls += 1;
            Some(vec![gone(polls)])
        });
        let elapsed = started.elapsed();
        let (stopped, quiesced) = frozen.expect("snapshots succeeded");
        assert!(!quiesced);
        assert_eq!(stopped.len(), usize::try_from(polls).expect("small count"));
        assert!(
            elapsed >= TEARDOWN_QUIESCE_TIMEOUT,
            "gave up after {elapsed:?}"
        );
        assert!(elapsed < TEARDOWN_QUIESCE_TIMEOUT + std::time::Duration::from_secs(1));
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_snapshot_is_not_frozen() {
        let mut polls = 0;
        let frozen = freeze_process_tree("test", || {
            polls += 1;
            (polls == 1).then(|| vec![gone(1)])
        });
        assert_eq!(frozen, None);
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_survivor_poll_is_unverified() {
        assert_eq!(await_killed_exit("test", || None), None);
    }

    fn command_output(success: bool) -> std::process::Output {
        #[cfg(windows)]
        let mut command = {
            let mut command = std::process::Command::new("cmd.exe");
            command.args(["/C", if success { "exit 0" } else { "exit 1" }]);
            command
        };
        #[cfg(not(windows))]
        let mut command = std::process::Command::new(if success { "true" } else { "false" });
        command.output().expect("run command")
    }

    fn successful_command_output() -> std::process::Output {
        command_output(true)
    }

    #[test]
    fn linux_process_stat_parser_reports_zombies_and_birth_markers() {
        let mut fields = vec!["Z", "42"];
        fields.extend(std::iter::repeat_n("0", 17));
        fields.push("987");
        let stat = format!("123 (worker ) name) {}", fields.join(" "));

        assert_eq!(parse_linux_process_stat(&stat), Some((42, 0, b'Z', 987)));
    }

    #[test]
    fn verified_session_kill_rejects_command_failure() {
        assert!(!verify_session_kill(
            Err(std::io::Error::other("kill command failed")),
            || panic!("liveness must not be checked after command failure"),
            std::time::Duration::ZERO,
        ));
    }

    #[test]
    fn verified_session_kill_accepts_already_dead_session() {
        // `tmux kill-session` / `screen -X quit` exit non-zero when the session
        // is already gone — the common case after a shell exits on its own.
        let mut probes = 0;
        assert!(verify_session_kill(
            Ok(command_output(false)),
            || {
                probes += 1;
                Ok(false)
            },
            std::time::Duration::ZERO,
        ));
        assert_eq!(probes, 1, "a failed kill is resolved by the probe");
    }

    #[test]
    fn verified_session_kill_rejects_failed_kill_of_live_session() {
        assert!(!verify_session_kill(
            Ok(command_output(false)),
            || Ok(true),
            std::time::Duration::ZERO,
        ));
    }

    #[test]
    fn verified_session_kill_rejects_session_that_survives() {
        let mut probes = 0;
        assert!(!verify_session_kill(
            Ok(successful_command_output()),
            || {
                probes += 1;
                Ok(true)
            },
            std::time::Duration::ZERO,
        ));
        assert_eq!(probes, 1, "the live session was probed before failure");
    }

    #[test]
    fn verified_session_kill_accepts_confirmed_disappearance() {
        assert!(verify_session_kill(
            Ok(successful_command_output()),
            || Ok(false),
            std::time::Duration::ZERO,
        ));
    }

    #[test]
    fn command_backends_issue_exact_kill_and_probe_commands() {
        let cases = [
            (
                ResolvedBackend::Tmux,
                "tmux",
                ["kill-session", "-t", "tm-test"].as_slice(),
                ["has-session", "-t", "tm-test"].as_slice(),
            ),
            (
                ResolvedBackend::Screen,
                "screen",
                ["-S", "tm-test", "-X", "quit"].as_slice(),
                ["-S", "tm-test", "-Q", "select", "."].as_slice(),
            ),
            (
                PSMUX,
                "psmux",
                ["kill-session", "-t", "tm-test"].as_slice(),
                ["has-session", "-t", "tm-test"].as_slice(),
            ),
        ];

        for (backend, program, kill_args, probe_args) in cases {
            let mut calls = Vec::new();
            let mut invocation = 0;
            assert!(backend.kill_session_with_executor(
                "tm-test",
                |actual_program, actual_args| {
                    calls.push((
                        actual_program.to_string(),
                        actual_args
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>(),
                    ));
                    invocation += 1;
                    Ok(command_output(invocation == 1))
                },
                std::time::Duration::ZERO,
            ));
            assert_eq!(
                calls,
                vec![
                    (
                        program.to_string(),
                        kill_args.iter().map(ToString::to_string).collect(),
                    ),
                    (
                        program.to_string(),
                        probe_args.iter().map(ToString::to_string).collect(),
                    ),
                ],
                "{backend:?} must verify its exact session after killing it"
            );
        }
    }

    #[test]
    fn command_backend_kill_failure_preserves_dependent_checkout() {
        for backend in [ResolvedBackend::Tmux, ResolvedBackend::Screen, PSMUX] {
            let mut calls = Vec::new();
            assert!(!backend.kill_session_with_executor(
                "tm-test",
                |program, args| {
                    calls.push((
                        program.to_string(),
                        args.iter().map(ToString::to_string).collect::<Vec<_>>(),
                    ));
                    Err(std::io::Error::other("kill failed"))
                },
                std::time::Duration::ZERO,
            ));
            assert_eq!(
                calls.len(),
                1,
                "{backend:?} must not probe after kill failure"
            );
        }
    }

    #[test]
    fn test_parse_backend() {
        assert_eq!(SessionBackend::parse_str("tmux"), SessionBackend::Tmux);
        assert_eq!(SessionBackend::parse_str("TMUX"), SessionBackend::Tmux);
        assert_eq!(SessionBackend::parse_str("screen"), SessionBackend::Screen);
        assert_eq!(SessionBackend::parse_str("dtach"), SessionBackend::Dtach);
        assert_eq!(SessionBackend::parse_str("DTACH"), SessionBackend::Dtach);
        assert_eq!(SessionBackend::parse_str("psmux"), SessionBackend::Psmux);
        assert_eq!(SessionBackend::parse_str("PSMUX"), SessionBackend::Psmux);
        assert_eq!(SessionBackend::parse_str("none"), SessionBackend::None);
        assert_eq!(SessionBackend::parse_str("auto"), SessionBackend::Auto);
        assert_eq!(SessionBackend::parse_str("smart"), SessionBackend::Auto);
        assert_eq!(SessionBackend::parse_str("invalid"), SessionBackend::None);
    }

    #[test]
    fn test_session_name() {
        let backend = ResolvedBackend::Tmux;
        let name = backend.session_name("12345678-1234-1234-1234-123456789012");
        assert_eq!(name, "tm-12345678");

        // Dtach uses same naming scheme
        let dtach_backend = ResolvedBackend::Dtach;
        let dtach_name = dtach_backend.session_name("12345678-1234-1234-1234-123456789012");
        assert_eq!(dtach_name, "tm-12345678");
    }

    #[cfg(unix)]
    #[test]
    fn stale_gc_candidate_matches_only_dtach_sockets() {
        // Our own session sockets: candidates.
        assert!(is_stale_gc_candidate("tm-01736dcb.sock"));
        assert!(is_stale_gc_candidate("tm-12345678.sock"));
        // Daemon control socket (`<16hex>.sock`): must NEVER be a candidate.
        assert!(!is_stale_gc_candidate("b7253cd8ed7892af.sock"));
        // Wrong extension / unrelated files.
        assert!(!is_stale_gc_candidate("tm-x.txt"));
        assert!(!is_stale_gc_candidate("okena.lock"));
        assert!(!is_stale_gc_candidate("remote.json"));
    }

    #[cfg(unix)]
    #[test]
    fn daemon_control_socket_matches_only_the_hashed_key_shape() {
        assert!(is_daemon_control_socket("b7253cd8ed7892af.sock"));
        assert!(is_daemon_control_socket("0000000000000000.sock"));
        // Session sockets, short/long keys and non-hex names are not control sockets.
        assert!(!is_daemon_control_socket("tm-01736dcb.sock"));
        assert!(!is_daemon_control_socket("b7253cd8ed7892a.sock"));
        assert!(!is_daemon_control_socket("b7253cd8ed7892af0.sock"));
        assert!(!is_daemon_control_socket("z7253cd8ed7892af.sock"));
        assert!(!is_daemon_control_socket("b7253cd8ed7892af.lock"));
    }

    #[cfg(unix)]
    #[test]
    fn foreign_daemon_detected_only_when_another_process_holds_a_control_socket() {
        let mine = std::path::PathBuf::from("/runtime/aaaaaaaaaaaaaaaa.sock");
        let theirs = std::path::PathBuf::from("/runtime/bbbbbbbbbbbbbbbb.sock");
        let crashed = std::path::PathBuf::from("/runtime/cccccccccccccccc.sock");
        let sockets = [mine.clone(), crashed.clone(), theirs.clone()];

        // Held by us, plus a crashed daemon's leftover file with no holder.
        let holders = std::collections::HashMap::from([
            (mine.clone(), vec![42_u32]),
            (crashed.clone(), Vec::new()),
        ]);
        assert_eq!(foreign_control_socket(&sockets, &holders, 42), None);

        // A live daemon we do not own blocks reconciliation.
        let holders = std::collections::HashMap::from([
            (mine.clone(), vec![42_u32]),
            (theirs.clone(), vec![99_u32]),
        ]);
        assert_eq!(
            foreign_control_socket(&sockets, &holders, 42),
            Some(&theirs)
        );
    }

    #[cfg(unix)]
    #[test]
    fn orphan_reconciliation_preserves_retained_sessions() {
        let sockets = [
            std::path::PathBuf::from("/runtime/tm-keep1234.sock"),
            std::path::PathBuf::from("/runtime/tm-drop5678.sock"),
            std::path::PathBuf::from("/runtime/daemon.sock"),
        ];
        let retained = std::collections::HashSet::from(["tm-keep1234".to_string()]);

        assert_eq!(
            orphaned_dtach_sockets(sockets.iter(), &retained),
            vec![(
                "tm-drop5678".to_string(),
                std::path::PathBuf::from("/runtime/tm-drop5678.sock")
            )]
        );
    }

    /// A pool in a scratch dir: `tm-*.sock` placeholders old enough to be
    /// reconciled, each with an optional owner tag. Nothing here is a real
    /// session; the kill is a recording closure.
    #[cfg(unix)]
    fn scratch_pool(sessions: &[(&str, Option<&str>)]) -> std::path::PathBuf {
        let pool = std::env::temp_dir().join(format!(
            "okena-reconcile-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&pool).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(600);
        for (session, owner) in sessions {
            let socket = pool.join(format!("{session}.sock"));
            std::fs::File::create(&socket)
                .unwrap()
                .set_modified(old)
                .unwrap();
            if let Some(owner) = owner {
                crate::dtach_pool::claim_session(&socket, owner);
            }
        }
        pool
    }

    #[cfg(unix)]
    struct Probe<'a> {
        /// Terminals of the reconciling daemon's own workspace (also retained).
        own: &'a [&'a str],
        retained: &'a [&'a str],
        control_socket_peer: bool,
        /// `None`: the process table cannot be read.
        attached: Option<&'a [&'a str]>,
    }

    #[cfg(unix)]
    const NOTHING_LIVE: Probe<'static> = Probe {
        own: &[],
        retained: &[],
        control_socket_peer: false,
        attached: Some(&[]),
    };

    #[cfg(unix)]
    fn reconcile_as(
        pool: &std::path::Path,
        lease: &crate::dtach_pool::DtachPoolLease,
        identity: &str,
        probe: Probe<'_>,
    ) -> PoolReconcile {
        let mut owned: std::collections::HashMap<String, Option<String>> = probe
            .retained
            .iter()
            .map(|name| {
                (
                    name.to_string(),
                    Some("/elsewhere/profiles/work".to_string()),
                )
            })
            .collect();
        owned.extend(
            probe
                .own
                .iter()
                .map(|name| (name.to_string(), Some(identity.to_string()))),
        );
        let identity = crate::dtach_pool::OwnerIdentity::new(identity, None);
        let attached = probe.attached.map(|names| {
            names
                .iter()
                .map(|name| pool.join(format!("{name}.sock")))
                .collect()
        });
        let mut killed = Vec::new();
        let report = reconcile_dtach_pool(
            pool,
            lease,
            Some(&identity),
            &owned,
            || probe.control_socket_peer,
            |_| attached,
            |name| killed.push(name.to_string()),
        );
        assert_eq!(killed, report.killed, "kills match the report");
        report
    }

    #[cfg(unix)]
    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[cfg(unix)]
    #[test]
    fn a_second_daemon_with_an_empty_workspace_leaves_the_first_ones_sessions_alone() {
        use crate::dtach_pool::DtachPoolLease;
        let user = "/home/u/.config/okena/profiles/default/";
        let sandbox = "/scratch/.config/okena/profiles/default/";
        let pool = scratch_pool(&[("tm-aaaa1111", Some(user)), ("tm-bbbb2222", Some(user))]);
        let leases = pool.join("leases");

        // The user's daemon is running; a sandbox daemon with a fresh config dir
        // lands in the same pool with an empty workspace.
        let users_daemon = DtachPoolLease::acquire_in(&leases).unwrap();
        let sandbox_daemon = DtachPoolLease::acquire_in(&leases).unwrap();
        let report = reconcile_as(&pool, &sandbox_daemon, sandbox, NOTHING_LIVE);
        assert_eq!(report.foreign, names(&["tm-aaaa1111", "tm-bbbb2222"]));
        assert!(report.killed.is_empty());

        // The user quit Okena; the panes live on in dtach. Still not ours.
        drop(users_daemon);
        let report = reconcile_as(&pool, &sandbox_daemon, sandbox, NOTHING_LIVE);
        assert_eq!(report.foreign, names(&["tm-aaaa1111", "tm-bbbb2222"]));
        assert!(report.killed.is_empty());

        // The user's own daemon, whose workspace no longer knows them, reclaims
        // them even while the sandbox is still running.
        let users_daemon = DtachPoolLease::acquire_in(&leases).unwrap();
        let report = reconcile_as(&pool, &users_daemon, user, NOTHING_LIVE);
        assert_eq!(report.killed, names(&["tm-aaaa1111", "tm-bbbb2222"]));
        let _ = std::fs::remove_dir_all(&pool);
    }

    #[cfg(unix)]
    #[test]
    fn a_pane_never_reattached_since_the_upgrade_is_claimed_by_its_own_daemon() {
        use crate::dtach_pool::DtachPoolLease;
        let user = "/home/u/.config/okena/profiles/default";
        let sandbox = "/scratch/.config/okena/profiles/default";
        // Panes of a project the user has not opened since upgrading: the
        // daemon spawns lazily, so they were never reattached or tagged.
        let pool = scratch_pool(&[("tm-unopened", None), ("tm-retainedx", None)]);
        let leases = pool.join("leases");

        // The user's daemon starts and reconciles; its workspace holds them.
        let users_daemon = DtachPoolLease::acquire_in(&leases).unwrap();
        let report = reconcile_as(
            &pool,
            &users_daemon,
            user,
            Probe {
                own: &["tm-unopened", "tm-retainedx"],
                ..NOTHING_LIVE
            },
        );
        assert_eq!(report, PoolReconcile::default());

        // The user quits Okena; a sandbox daemon with an empty workspace starts
        // and no other daemon is live. The panes are tagged, so not its own.
        drop(users_daemon);
        let sandbox_daemon = DtachPoolLease::acquire_in(&leases).unwrap();
        let report = reconcile_as(&pool, &sandbox_daemon, sandbox, NOTHING_LIVE);
        assert_eq!(report.foreign, names(&["tm-retainedx", "tm-unopened"]));
        assert!(report.killed.is_empty());
        let _ = std::fs::remove_dir_all(&pool);
    }

    #[cfg(unix)]
    #[test]
    fn a_workspace_copied_from_a_live_daemon_does_not_claim_its_sessions() {
        use crate::dtach_pool::DtachPoolLease;
        let user = "/home/u/.config/okena/profiles/default";
        let sandbox = "/scratch/.config/okena/profiles/default";
        // The user's daemon predates owner tags, so its panes are untagged.
        let pool = scratch_pool(&[("tm-userpane", None)]);
        let leases = pool.join("leases");

        // A sandbox seeded with a copy of the user's workspace starts while the
        // user's daemon runs: same terminal ids, but not its sessions.
        let users_daemon = DtachPoolLease::acquire_in(&leases).unwrap();
        let sandbox_daemon = DtachPoolLease::acquire_in(&leases).unwrap();
        let copied = Probe {
            own: &["tm-userpane"],
            ..NOTHING_LIVE
        };
        assert_eq!(
            reconcile_as(&pool, &sandbox_daemon, sandbox, copied),
            PoolReconcile::default()
        );
        let user_identity = crate::dtach_pool::OwnerIdentity::new(user, None);
        assert_eq!(
            crate::dtach_pool::session_owner(&pool.join("tm-userpane.sock"), Some(&user_identity)),
            crate::dtach_pool::SessionOwner::Untagged
        );

        // A daemon from before leases is seen by its process instead.
        drop(users_daemon);
        let copied_with_old_daemon_running = Probe {
            own: &["tm-userpane"],
            control_socket_peer: true,
            ..NOTHING_LIVE
        };
        reconcile_as(
            &pool,
            &sandbox_daemon,
            sandbox,
            copied_with_old_daemon_running,
        );
        assert_eq!(
            crate::dtach_pool::session_owner(&pool.join("tm-userpane.sock"), Some(&user_identity)),
            crate::dtach_pool::SessionOwner::Untagged
        );
        let _ = std::fs::remove_dir_all(&pool);
    }

    #[cfg(unix)]
    #[test]
    fn the_default_profile_tags_a_named_profiles_legacy_pane_as_that_profiles() {
        // A named profile's pane from before profile isolation still lives in
        // the default pool dir, and nobody has opened it since the upgrade.
        let pool = scratch_pool(&[("tm-workpane", None)]);
        let lease = crate::dtach_pool::DtachPoolLease::acquire_in(&pool.join("leases")).unwrap();
        let default = "/home/u/.config/okena/profiles/default";
        reconcile_as(
            &pool,
            &lease,
            default,
            Probe {
                retained: &["tm-workpane"],
                ..NOTHING_LIVE
            },
        );
        // `reconcile_as` gives retained-only sessions the tag below.
        let work = crate::dtach_pool::OwnerIdentity::new("/elsewhere/profiles/work", None);
        assert_eq!(
            crate::dtach_pool::session_owner(&pool.join("tm-workpane.sock"), Some(&work)),
            crate::dtach_pool::SessionOwner::Us
        );
        let _ = std::fs::remove_dir_all(&pool);
    }

    #[cfg(unix)]
    #[test]
    fn an_owner_tag_without_its_socket_is_cleaned_up_once_old() {
        let pool = scratch_pool(&[("tm-live", Some("/cfg/profiles/default"))]);
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(600);
        let set_old = |path: &std::path::Path| {
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(old)
                .unwrap();
        };
        let live_tag = pool.join("tm-live.owner");
        set_old(&live_tag);
        let orphan_tag = pool.join("tm-gone.owner");
        std::fs::write(&orphan_tag, b"/cfg/profiles/default").unwrap();
        let fresh_tag = pool.join("tm-starting.owner");
        std::fs::write(&fresh_tag, b"/cfg/profiles/default").unwrap();

        assert!(!is_orphaned_owner_tag(&live_tag));
        assert!(
            !is_orphaned_owner_tag(&fresh_tag),
            "its dtach may be starting"
        );
        assert!(!is_orphaned_owner_tag(&orphan_tag), "too fresh as well");
        set_old(&orphan_tag);
        assert!(is_orphaned_owner_tag(&orphan_tag));
        assert!(!is_orphaned_owner_tag(&pool.join("tm-live.sock")));
        let _ = std::fs::remove_dir_all(&pool);
    }

    #[cfg(unix)]
    #[test]
    fn untagged_sessions_are_reclaimed_only_while_no_other_daemon_is_live() {
        use crate::dtach_pool::DtachPoolLease;
        let me = "/home/u/.config/okena/profiles/default/";
        let pool = scratch_pool(&[("tm-legacy1", None), ("tm-legacy2", None)]);
        let leases = pool.join("leases");
        let mine = DtachPoolLease::acquire_in(&leases).unwrap();

        // Another daemon holds a lease: its sessions may still be untagged.
        let peer = DtachPoolLease::acquire_in(&leases).unwrap();
        let report = reconcile_as(&pool, &mine, me, NOTHING_LIVE);
        assert_eq!(report.untagged_kept, names(&["tm-legacy1", "tm-legacy2"]));
        drop(peer);

        // A daemon from before leases, seen by its control socket.
        let report = reconcile_as(
            &pool,
            &mine,
            me,
            Probe {
                control_socket_peer: true,
                ..NOTHING_LIVE
            },
        );
        assert_eq!(report.untagged_kept, names(&["tm-legacy1", "tm-legacy2"]));

        // Nobody else is live: they are leftovers.
        let report = reconcile_as(&pool, &mine, me, NOTHING_LIVE);
        assert_eq!(report.killed, names(&["tm-legacy1", "tm-legacy2"]));
        let _ = std::fs::remove_dir_all(&pool);
    }

    #[cfg(unix)]
    #[test]
    fn our_own_session_with_a_live_client_or_unknown_attachment_survives() {
        let me = "/home/u/.config/okena/profiles/default/";
        let pool = scratch_pool(&[
            ("tm-attached", Some(me)),
            ("tm-orphaned", Some(me)),
            ("tm-retained", Some(me)),
        ]);
        let lease = crate::dtach_pool::DtachPoolLease::acquire_in(&pool.join("leases")).unwrap();

        let report = reconcile_as(
            &pool,
            &lease,
            me,
            Probe {
                own: &["tm-retained"],
                attached: Some(&["tm-attached"]),
                ..NOTHING_LIVE
            },
        );
        assert_eq!(
            report,
            PoolReconcile {
                killed: names(&["tm-orphaned"]),
                attached: names(&["tm-attached"]),
                ..PoolReconcile::default()
            }
        );

        let report = reconcile_as(
            &pool,
            &lease,
            me,
            Probe {
                own: &["tm-retained"],
                attached: None,
                ..NOTHING_LIVE
            },
        );
        assert_eq!(
            report,
            PoolReconcile {
                unprobed: names(&["tm-attached", "tm-orphaned"]),
                ..PoolReconcile::default()
            }
        );
        let _ = std::fs::remove_dir_all(&pool);
    }

    #[cfg(unix)]
    #[test]
    fn a_fresh_session_is_never_reconciled() {
        // A socket younger than the GC age may belong to a terminal created after
        // the workspace snapshot.
        let me = "/home/u/.config/okena/profiles/default/";
        let pool = scratch_pool(&[]);
        let socket = pool.join("tm-fresh.sock");
        std::fs::File::create(&socket).unwrap();
        crate::dtach_pool::claim_session(&socket, me);
        let lease = crate::dtach_pool::DtachPoolLease::acquire_in(&pool.join("leases")).unwrap();
        assert_eq!(
            reconcile_as(&pool, &lease, me, NOTHING_LIVE),
            PoolReconcile::default()
        );
        let _ = std::fs::remove_dir_all(&pool);
    }

    #[cfg(unix)]
    #[test]
    fn non_default_profiles_get_isolated_dtach_socket_directories() {
        let base = std::path::PathBuf::from("/tmp/okena-501");

        assert_eq!(profile_scoped_dtach_socket_dir(base.clone(), None), base);
        assert_eq!(
            profile_scoped_dtach_socket_dir(base.clone(), Some("default")),
            base
        );
        assert_eq!(
            profile_scoped_dtach_socket_dir(base.clone(), Some("work-client")),
            base.join("profiles").join("work-client")
        );
    }

    #[cfg(unix)]
    #[test]
    fn named_profile_reuses_legacy_socket_before_creating_an_isolated_one() {
        let base = std::env::temp_dir().join(format!(
            "okena-profile-socket-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let legacy = base.join("tm-legacy.sock");
        std::fs::write(&legacy, b"").unwrap();

        assert_eq!(
            profile_dtach_socket_path(&base, Some("work"), "tm-legacy"),
            legacy
        );
        std::fs::remove_file(&legacy).unwrap();
        assert_eq!(
            profile_dtach_socket_path(&base, Some("work"), "tm-legacy"),
            base.join("profiles/work/tm-legacy.sock")
        );
        let _ = std::fs::remove_dir_all(base);
    }

    #[cfg(unix)]
    #[test]
    fn profile_reaping_refuses_live_sessions_and_removes_dead_sockets() {
        let profile_id = format!("test-profile-{}", uuid::Uuid::new_v4());
        let dir = okena_core::profiles::dtach_socket_dir_for_profile(&profile_id);
        std::fs::create_dir_all(&dir).unwrap();
        let socket_path = dir.join("tm-profile-test.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();

        assert!(reap_dtach_profile_sessions(&profile_id).is_err());
        assert!(socket_path.exists());

        drop(listener);
        assert_eq!(reap_dtach_profile_sessions(&profile_id).unwrap(), 1);
        assert!(!socket_path.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn dtach_teardown_preserves_socket_until_its_master_is_dead() {
        let session_name = format!("tm-live-test-{}", std::process::id());
        let socket_path = get_dtach_socket_path(&session_name);
        std::fs::create_dir_all(socket_path.parent().expect("socket parent")).unwrap();
        let _ = std::fs::remove_file(&socket_path);
        let listener = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();

        ResolvedBackend::Dtach.kill_session(&session_name);
        assert!(
            socket_path.exists(),
            "a socket that still accepts connections must stay discoverable"
        );

        drop(listener);
        ResolvedBackend::Dtach.kill_session(&session_name);
        assert!(
            !socket_path.exists(),
            "a dead socket should be removed once liveness is verified"
        );
    }

    /// Run the ported WSL teardown against a real process tree. WSL is Linux, so
    /// the script under test here is byte-for-byte the one that runs in the
    /// distro; only `wsl.exe` and the `lsof` holder lookup are stubbed.
    #[cfg(target_os = "linux")]
    fn run_wsl_teardown_fixture(prelude: &str, root: u32, socket: &std::path::Path) -> bool {
        // A zombie holds no descriptors, so lsof would not list it either.
        let script = format!(
            r#"SOCK={}
holders() {{
  read -r __s 2>/dev/null < /proc/{root}/stat || return 0
  set -- ${{__s##*") "}}
  [ "${{1:-Z}}" = Z ] && return 0
  echo {root}
}}
{prelude}
{}"#,
            shell_escape(&socket.to_string_lossy()),
            WSL_DTACH_TEARDOWN_ALGORITHM
        );
        std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .status()
            .expect("teardown script runs")
            .success()
    }

    /// Every pid of a `sh -> {sh -> sleep, sleep}` tree, once it is fully spawned.
    #[cfg(target_os = "linux")]
    fn wsl_teardown_fixture_tree(root: u32) -> Vec<i32> {
        let root_pid = i32::try_from(root).expect("pid fits in i32");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let children = tracked_descendants(&[tracked_process(root_pid).expect("root is live")]);
            if children.len() >= 3 {
                let mut pids: Vec<i32> = children.iter().map(|process| process.pid).collect();
                pids.push(root_pid);
                return pids;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "fixture tree did not reach three descendants"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[cfg(target_os = "linux")]
    fn spawn_wsl_teardown_fixture() -> std::process::Child {
        std::process::Command::new("sh")
            .args(["-c", "sh -c 'sleep 300 & wait' & sleep 300"])
            .spawn()
            .expect("spawn fixture tree")
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wsl_dtach_teardown_kills_the_descendant_tree_and_unlinks_the_socket() {
        let socket = std::env::temp_dir().join(format!(
            "okena-wsl-teardown-ok-{}-{}.sock",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&socket, b"").expect("socket placeholder");
        let mut root = spawn_wsl_teardown_fixture();
        let pids = wsl_teardown_fixture_tree(root.id());

        let verified = run_wsl_teardown_fixture("", root.id(), &socket);
        let _ = root.wait();

        assert!(verified, "a fully reaped tree must report success");
        assert!(!socket.exists(), "a verified teardown unlinks the socket");
        for pid in pids {
            assert!(
                tracked_process(pid).is_none_or(|process| !same_process_is_alive(process)),
                "pid {pid} survived the teardown"
            );
        }
    }

    /// Descendants that shrug off every signal — the HUP-ignoring case the old
    /// `lsof … | xargs kill; rm -f` never noticed.
    #[cfg(target_os = "linux")]
    #[test]
    fn wsl_dtach_teardown_keeps_the_socket_when_the_tree_survives() {
        let socket = std::env::temp_dir().join(format!(
            "okena-wsl-teardown-survivor-{}-{}.sock",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&socket, b"").expect("socket placeholder");
        let mut root = spawn_wsl_teardown_fixture();
        let pids = wsl_teardown_fixture_tree(root.id());

        let verified = run_wsl_teardown_fixture("kill() { return 0; }", root.id(), &socket);

        assert!(!verified, "a surviving tree must report failure");
        assert!(
            socket.exists(),
            "a failed teardown keeps the socket as a retry handle"
        );
        assert!(
            pids.iter()
                .all(|pid| tracked_process(*pid).is_some_and(same_process_is_alive)),
            "the fixture tree must still be intact for the retry"
        );

        for pid in &pids {
            // SAFETY: every pid came from this test's own fixture tree.
            unsafe { libc::kill(*pid, libc::SIGKILL) };
        }
        let _ = root.wait();
        let _ = std::fs::remove_file(&socket);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wsl_dtach_teardown_unlinks_a_socket_nothing_holds() {
        let socket = std::env::temp_dir().join(format!(
            "okena-wsl-teardown-empty-{}-{}.sock",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&socket, b"").expect("socket placeholder");

        // A pid that cannot exist stands in for "lsof found no holder".
        assert!(run_wsl_teardown_fixture("", u32::MAX, &socket));
        assert!(!socket.exists());
    }

    #[test]
    fn wsl_dtach_teardown_script_binds_the_socket_and_the_lsof_lookup() {
        let script = wsl_dtach_teardown_script("/tmp/okena-dtach/tm-x'y.sock");

        assert!(script.starts_with("SOCK='/tmp/okena-dtach/tm-x'\\''y.sock'\n"));
        assert!(script.contains("holders() { lsof -t \"$SOCK\" 2>/dev/null; }"));
        assert!(script.ends_with(WSL_DTACH_TEARDOWN_ALGORITHM));
    }

    #[cfg(unix)]
    #[test]
    fn dtach_teardown_reaps_the_real_child_process_tree() {
        if std::process::Command::new("dtach")
            .arg("--help")
            .output()
            .is_err()
        {
            return;
        }

        let unique = format!("{}-{}", std::process::id(), uuid::Uuid::new_v4());
        let session_name = format!("tm-tree-test-{unique}");
        let socket_path = get_dtach_socket_path(&session_name);
        std::fs::create_dir_all(socket_path.parent().expect("socket parent")).unwrap();
        let _ = std::fs::remove_file(&socket_path);
        let temp_dir = std::env::temp_dir().join(format!("okena-dtach-tree-{unique}"));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let shell_pid_file = temp_dir.join("shell.pid");
        let child_pid_file = temp_dir.join("child.pid");
        let command = format!(
            "echo $$ > {}; sleep 30 & echo $! > {}; wait",
            shell_escape(&shell_pid_file.to_string_lossy()),
            shell_escape(&child_pid_file.to_string_lossy())
        );
        let status = std::process::Command::new("dtach")
            .args([
                "-n",
                socket_path.to_str().unwrap(),
                "-E",
                "sh",
                "-c",
                &command,
            ])
            .status()
            .unwrap();
        assert!(status.success());

        for _ in 0..100 {
            if socket_path.exists() && shell_pid_file.exists() && child_pid_file.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let shell_pid: i32 = std::fs::read_to_string(&shell_pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let child_pid: i32 = std::fs::read_to_string(&child_pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();

        ResolvedBackend::Dtach.kill_session(&session_name);
        for _ in 0..100 {
            if !raw_process_is_alive(shell_pid) && !raw_process_is_alive(child_pid) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let shell_alive = raw_process_is_alive(shell_pid);
        let child_alive = raw_process_is_alive(child_pid);
        if shell_alive {
            // SAFETY: positive PID was written by this test-owned shell; kill(2)
            // takes no pointers and cleanup ignores a concurrent exit.
            unsafe { libc::kill(shell_pid, libc::SIGKILL) };
        }
        if child_alive {
            // SAFETY: positive PID was written by this test-owned child; kill(2)
            // takes no pointers and cleanup ignores a concurrent exit.
            unsafe { libc::kill(child_pid, libc::SIGKILL) };
        }
        let _ = std::fs::remove_file(&socket_path);
        let _ = std::fs::remove_dir_all(&temp_dir);

        assert!(!shell_alive, "dtach shell survived teardown");
        assert!(!child_alive, "dtach grandchild survived teardown");
    }

    #[cfg(unix)]
    #[test]
    fn too_fresh_to_gc_respects_min_age() {
        use std::time::Duration;
        assert!(is_too_fresh_to_gc(Duration::from_secs(0)));
        assert!(is_too_fresh_to_gc(Duration::from_secs(30)));
        // At or beyond the threshold the file is old enough to GC.
        assert!(!is_too_fresh_to_gc(DTACH_SOCKET_GC_MIN_AGE));
        assert!(!is_too_fresh_to_gc(Duration::from_secs(120)));
    }

    #[test]
    fn test_dtach_socket_path() {
        let backend = ResolvedBackend::Dtach;
        // socket_path expects terminal_id directly, not session_name
        let path = backend.socket_path("tm-12345678");
        assert!(path.is_some());
        let path = path.unwrap();
        assert!(path.to_string_lossy().contains("tm-12345678.sock"));

        // Non-dtach backends should return None
        let tmux_backend = ResolvedBackend::Tmux;
        assert!(tmux_backend.socket_path("tm-12345678").is_none());
    }

    #[test]
    fn test_dtach_build_command() {
        let backend = ResolvedBackend::Dtach;
        let result = backend.build_command("test-session", "/home/user", None, &[]);
        assert!(result.is_some());
        let (program, args) = result.unwrap();
        assert_eq!(program, "sh");
        assert_eq!(args.len(), 2);
        assert_eq!(args[0], "-c");
        assert!(args[1].contains("dtach -A"));
        assert!(args[1].contains("-E -r winch"));
    }

    #[test]
    fn test_dtach_build_command_with_custom_command() {
        let backend = ResolvedBackend::Dtach;
        let result = backend.build_command("test-session", "/home/user", Some("npm run dev"), &[]);
        assert!(result.is_some());
        let (program, args) = result.unwrap();
        assert_eq!(program, "sh");
        assert_eq!(args[0], "-c");
        assert!(args[1].contains("dtach -A"));
        // Inner command uses the user's shell with -ic
        assert!(args[1].contains("-ic"));
        assert!(args[1].contains("npm run dev"));
    }

    #[test]
    fn test_tmux_build_command_with_custom_command() {
        let backend = ResolvedBackend::Tmux;
        let result = backend.build_command("test-session", "/home/user", Some("npm run dev"), &[]);
        assert!(result.is_some());
        let (program, args) = result.unwrap();
        assert_eq!(program, "sh");
        assert_eq!(args[0], "-c");
        assert!(args[1].contains("tmux new-session -d"));
        assert!(args[1].contains("exec tmux attach-session -t '=test-session'"));
        // Inner command uses the user's shell with -ic
        assert!(args[1].contains("'-ic'"));
        assert!(args[1].contains("npm run dev"));
    }

    #[test]
    fn test_tmux_build_command_without_command() {
        let backend = ResolvedBackend::Tmux;
        let result = backend.build_command("test-session", "/home/user", None, &[]);
        assert!(result.is_some());
        let (_, args) = result.unwrap();
        // Without a command, no '-ic' should appear after the cwd
        assert!(!args[1].contains("'-ic'"));
    }

    #[test]
    fn test_screen_build_command_with_custom_command() {
        let backend = ResolvedBackend::Screen;
        let result = backend.build_command("test-session", "/home/user", Some("npm run dev"), &[]);
        assert!(result.is_some());
        let (program, args) = result.unwrap();
        assert_eq!(program, "sh");
        assert_eq!(args[0], "-c");
        let session_args = format!(
            "'-D' '-R' 'test-session' {} '-ic' 'npm run dev'",
            shell_escape(&user_shell())
        );
        assert!(
            args[1].contains(&format!("exec screen -c \"$rc\" {session_args}")),
            "script: {}",
            args[1]
        );
        let rc_dir = shell_escape(&okena_runtime_dir().to_string_lossy());
        assert!(
            args[1].starts_with(&format!("dir={rc_dir}; ")),
            "script: {}",
            args[1]
        );
    }

    #[test]
    fn screen_session_args_preserve_a_custom_argv() {
        let command_args = vec!["-lc".to_string(), "echo 'hi there'".to_string()];
        assert_eq!(
            screen_session_args(
                "tm-test",
                Some(SessionCommand::Program {
                    program: "/bin/bash",
                    args: &command_args,
                }),
            ),
            ["-D", "-R", "tm-test", "/bin/bash", "-lc", "echo 'hi there'"]
        );
        assert_eq!(
            screen_session_args("tm-test", None),
            ["-D", "-R", "tm-test"]
        );
    }

    /// Runs [`screen_launch_script`] against a stub `screen` that records its
    /// argv and the rc file it was given. Returns `(argv, rc contents)`.
    #[cfg(unix)]
    fn run_screen_launch_script(
        home_screenrc: Option<&str>,
        screenrc_env: Option<&str>,
        rc_dir_is_writable: bool,
    ) -> (Vec<String>, String) {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!(
            "okena-screenrc-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let home = root.join("home");
        let bin = root.join("bin");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        if let Some(contents) = home_screenrc {
            std::fs::write(home.join(".screenrc"), contents).unwrap();
        }
        let stub = bin.join("screen");
        std::fs::write(
            &stub,
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$STUB_OUT/argv\"\n\
             if [ \"$1\" = -c ]; then cat \"$2\" > \"$STUB_OUT/rc\"; fi\n",
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();

        let rc_dir = root.join("runtime dir");
        if !rc_dir_is_writable {
            // A regular file where the directory should be makes `mkdir -p` fail.
            std::fs::write(&rc_dir, b"").unwrap();
        }
        let script = screen_launch_script(
            &shell_escape(&rc_dir.to_string_lossy()),
            &screen_session_args("tm-test", None),
        );
        let mut command = std::process::Command::new("sh");
        command
            .arg("-c")
            .arg(&script)
            .env("HOME", &home)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("STUB_OUT", &root)
            .env_remove("SCREENRC");
        if let Some(path) = screenrc_env {
            command.env("SCREENRC", path);
        }
        let status = command.status().unwrap();
        assert!(status.success(), "script failed: {script}");

        let argv = std::fs::read_to_string(root.join("argv"))
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        let rc = std::fs::read_to_string(root.join("rc")).unwrap_or_default();
        if rc_dir_is_writable {
            let leftovers: Vec<_> = std::fs::read_dir(&rc_dir)
                .unwrap()
                .flatten()
                .map(|entry| entry.file_name())
                .collect();
            assert_eq!(
                leftovers,
                [SCREEN_RC_FILE_NAME],
                "temp rc must be renamed away"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
        (argv, rc)
    }

    #[cfg(unix)]
    #[test]
    fn screen_launches_with_okena_rc_that_keeps_the_primary_screen() {
        let (argv, rc) = run_screen_launch_script(None, None, true);
        assert_eq!(argv[0], "-c");
        assert!(argv[1].ends_with(&format!("/runtime dir/{SCREEN_RC_FILE_NAME}")));
        assert_eq!(argv[2..], ["-D", "-R", "tm-test"]);
        assert_eq!(rc, "termcapinfo * ti@:te@\n");
    }

    #[cfg(unix)]
    #[test]
    fn screen_rc_sources_the_users_screenrc_before_okena_settings() {
        let (_, rc) = run_screen_launch_script(Some("defscrollback 5000\n"), None, true);
        assert_eq!(rc, "source \"$HOME/.screenrc\"\ntermcapinfo * ti@:te@\n");
    }

    #[cfg(unix)]
    #[test]
    fn screen_rc_follows_screenrc_env_like_screen_does() {
        // `$SCREENRC` replaces `~/.screenrc` in screen's own lookup, even when
        // it points at nothing, so the generated rc must not fall back either.
        let (_, rc) =
            run_screen_launch_script(Some("defscrollback 5000\n"), Some("/nonexistent/rc"), true);
        assert_eq!(rc, "termcapinfo * ti@:te@\n");

        let user_rc = std::env::temp_dir().join(format!(
            "okena-screenrc-env-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&user_rc, "defscrollback 5000\n").unwrap();
        let (_, rc) = run_screen_launch_script(None, Some(&user_rc.to_string_lossy()), true);
        let _ = std::fs::remove_file(&user_rc);
        assert_eq!(rc, "source \"$SCREENRC\"\ntermcapinfo * ti@:te@\n");
    }

    #[cfg(unix)]
    #[test]
    fn screen_still_starts_when_its_rc_cannot_be_written() {
        let (argv, rc) = run_screen_launch_script(None, None, false);
        assert_eq!(argv, ["-D", "-R", "tm-test"]);
        assert_eq!(rc, "");
    }

    #[test]
    #[cfg(windows)]
    fn test_build_wsl_session_command_screen_uses_okena_rc() {
        let (program, args) = ResolvedBackend::Screen
            .build_wsl_session_command(Some("Ubuntu"), "tm-12345678", "/home/user", None, &[])
            .unwrap();
        assert_eq!(program, "wsl.exe");
        let inner_cmd = args.last().unwrap();
        assert!(
            inner_cmd.starts_with(&format!("dir={WSL_SCREEN_RC_DIR}; ")),
            "inner cmd: {inner_cmd}"
        );
        assert!(
            inner_cmd.contains("exec screen -c \"$rc\" '-D' '-R' 'tm-12345678'"),
            "inner cmd: {inner_cmd}"
        );
    }

    #[test]
    fn test_psmux_build_command_minimal() {
        let backend = PSMUX;
        // Use forward slashes so the test passes on Unix CI; on Windows in
        // production Path::file_name handles both separators identically.
        let result = backend.build_command("tm-12345678", "C:/projects/app", None, &[]);
        assert!(result.is_some());
        let (program, args) = result.unwrap();
        assert_eq!(program, "psmux");
        assert_eq!(args[0], "new-session");
        assert_eq!(args[1], "-A");
        // -A is followed directly by -s NAME -c CWD (no -e) when no extra_env
        assert_eq!(args[2], "-s");
        assert_eq!(args[3], "tm-12345678");
        assert_eq!(args[4], "-c");
        assert_eq!(args[5], "C:/projects/app");
        // No program or argv delimiter before the session setup commands.
        assert_eq!(args[6], ";");
        let semi_count = args.iter().filter(|a| a.as_str() == ";").count();
        assert_eq!(
            semi_count, 4,
            "expected four `;` separators (status, mouse, automatic-rename, rename-window)"
        );
        assert!(args.iter().any(|a| a == "rename-window"));
        assert_eq!(
            args.last().unwrap(),
            "app",
            "window name = last cwd segment"
        );
    }

    #[test]
    fn test_psmux_build_command_with_custom_command() {
        let backend = PSMUX;
        let result = backend.build_command("tm-test", "C:\\src", Some("npm run dev"), &[]);
        assert!(result.is_some());
        let (program, args) = result.unwrap();
        assert_eq!(program, "psmux");
        assert_eq!(&args[6..11], ["--", "cmd.exe", "/c", "npm run dev", ";"]);
    }

    #[test]
    fn test_psmux_preserves_exact_custom_command_argv() {
        let backend = PSMUX;
        let command_args = vec![
            "/V:ON".to_string(),
            "/C".to_string(),
            "echo !ERRORLEVEL! & cmd /K".to_string(),
        ];
        let (_, args) = backend
            .build_command_with_custom(
                "tm-test",
                "C:\\src",
                Some(SessionCommand::Program {
                    program: "cmd.exe",
                    args: &command_args,
                }),
                &[],
            )
            .unwrap();

        assert_eq!(
            &args[6..12],
            [
                "--",
                "cmd.exe",
                "/V:ON",
                "/C",
                "echo !ERRORLEVEL! & cmd /K",
                ";"
            ]
        );
    }

    #[test]
    fn test_psmux_direct_argv_requires_command_list_support() {
        for (version, direct_argv) in [
            ("tmux 3.4.0\r\npsmux 3.4.0 (20aa1d7 2026-10-13)\r\n", true),
            ("psmux 4.0.0", true),
            ("tmux 3.3.8\npsmux 3.3.8 (66cf613 2026-08-18)\n", false),
            ("tmux 3.4.0", false),
        ] {
            assert_eq!(
                psmux_supports_direct_argv(version),
                direct_argv,
                "{version:?}"
            );
        }
    }

    #[test]
    fn test_psmux_legacy_version_preserves_command_list() {
        let backend = ResolvedBackend::Psmux { direct_argv: false };
        let (_, args) = backend
            .build_command("tm-test", "C:/src", Some("echo ready"), &[])
            .unwrap();
        assert_eq!(
            &args[6..13],
            ["cmd.exe", "/c", "echo ready", ";", "set", "status", "off"]
        );
    }

    #[test]
    fn test_psmux_build_command_with_extra_env() {
        let backend = PSMUX;
        let env = vec![("CLAUDE_CONFIG_DIR".to_string(), Some("C:\\tmp".to_string()))];
        let (_, args) = backend
            .build_command("tm-test", "C:\\tmp", None, &env)
            .unwrap();
        // -e KEY=VAL must appear before -s so psmux applies it to the new session
        let e_pos = args.iter().position(|a| a == "-e").expect("-e in args");
        let s_pos = args.iter().position(|a| a == "-s").expect("-s in args");
        assert!(e_pos < s_pos, "expected -e before -s");
        assert_eq!(args[e_pos + 1], "CLAUDE_CONFIG_DIR=C:\\tmp");
    }

    #[test]
    fn test_psmux_socket_path_returns_none() {
        // psmux uses TCP IPC, not socket files
        assert!(PSMUX.socket_path("tm-anything").is_none());
    }

    #[test]
    fn test_psmux_supports_persistence() {
        assert!(PSMUX.supports_persistence());
    }

    #[test]
    fn test_none_build_command() {
        let backend = ResolvedBackend::None;
        assert!(
            backend
                .build_command("test-session", "/home/user", None, &[])
                .is_none()
        );
        assert!(
            backend
                .build_command("test-session", "/home/user", Some("echo hi"), &[])
                .is_none()
        );
    }

    #[test]
    fn test_tmux_build_command_with_extra_env() {
        let backend = ResolvedBackend::Tmux;
        let env = vec![(
            "CLAUDE_CONFIG_DIR".to_string(),
            Some("/tmp/foo".to_string()),
        )];
        let (_, args) = backend
            .build_command("tm-test", "/tmp", None, &env)
            .unwrap();
        // -e KEY=VAL must appear before -s so tmux applies it to the new session
        assert!(
            args[1].contains("-e 'CLAUDE_CONFIG_DIR=/tmp/foo'"),
            "expected -e flag, got: {}",
            args[1]
        );
        let env_pos = args[1].find("-e ").unwrap();
        let s_pos = args[1].find("-s ").unwrap();
        assert!(env_pos < s_pos, "expected -e before -s in: {}", args[1]);
        // The long-lived attach client must not carry the values in its argv.
        let (create, attach) = args[1].split_once("; exec tmux attach-session").unwrap();
        assert!(create.contains("new-session -d -e "), "got: {create}");
        assert!(!attach.contains("/tmp/foo"), "got: {attach}");
    }

    #[test]
    fn test_tmux_build_command_unsets_env() {
        let backend = ResolvedBackend::Tmux;
        let env = vec![("CLAUDE_CONFIG_DIR".to_string(), None)];
        let (_, args) = backend
            .build_command("tm-test", "/tmp", None, &env)
            .unwrap();
        // A removal has no `-e` flag but clears the var from the session env.
        assert!(
            !args[1].contains("-e "),
            "removal must not emit an -e flag, got: {}",
            args[1]
        );
        assert!(
            args[1].contains("set-environment -u 'CLAUDE_CONFIG_DIR'"),
            "expected session-env unset, got: {}",
            args[1]
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_build_wsl_session_command_dtach() {
        let backend = ResolvedBackend::Dtach;
        let result = backend.build_wsl_session_command(
            Some("Ubuntu"),
            "tm-12345678",
            "/home/user/project",
            None,
            &[],
        );
        assert!(result.is_some());
        let (program, args) = result.unwrap();
        assert_eq!(program, "wsl.exe");
        assert!(args.contains(&"-d".to_string()));
        assert!(args.contains(&"Ubuntu".to_string()));
        assert!(args.contains(&"--".to_string()));
        assert!(args.contains(&"sh".to_string()));
        assert!(args.contains(&"-c".to_string()));
        // The inner command should contain dtach with WSL-native socket path
        let inner_cmd = args.last().unwrap();
        assert!(inner_cmd.contains("dtach -A"), "inner cmd: {}", inner_cmd);
        assert!(
            inner_cmd.contains("-E -r winch"),
            "inner cmd: {}",
            inner_cmd
        );
        // Must use WSL-native socket path, not Windows temp dir
        assert!(
            inner_cmd.contains("/tmp/okena-dtach/"),
            "socket path should be WSL-native: {}",
            inner_cmd
        );
        // Must use $SHELL (resolved inside WSL), not /bin/sh
        assert!(
            inner_cmd.contains("\"$SHELL\""),
            "should use $SHELL not /bin/sh: {}",
            inner_cmd
        );
        assert!(
            !inner_cmd.contains("/bin/sh"),
            "should not contain /bin/sh: {}",
            inner_cmd
        );
    }

    #[test]
    #[cfg(windows)]
    fn wsl_dtach_requires_teardown_dependencies() {
        let resolved = resolve_wsl_backend_with_probe(SessionBackend::Dtach, |tool| {
            matches!(tool, "dtach" | "xargs")
        });

        assert_eq!(resolved, ResolvedBackend::None);
    }

    #[test]
    #[cfg(windows)]
    fn wsl_auto_skips_unteardownable_dtach() {
        let resolved = resolve_wsl_backend_with_probe(SessionBackend::Auto, |tool| {
            matches!(tool, "dtach" | "tmux" | "xargs")
        });

        assert_eq!(resolved, ResolvedBackend::Tmux);
    }

    #[test]
    #[cfg(windows)]
    fn test_build_wsl_session_command_tmux() {
        let backend = ResolvedBackend::Tmux;
        let result = backend.build_wsl_session_command(
            Some("Ubuntu"),
            "tm-12345678",
            "/home/user/project",
            None,
            &[],
        );
        assert!(result.is_some());
        let (program, args) = result.unwrap();
        assert_eq!(program, "wsl.exe");
        let inner_cmd = args.last().unwrap();
        assert!(
            inner_cmd.contains("exec tmux attach-session"),
            "inner cmd: {}",
            inner_cmd
        );
        assert!(
            inner_cmd.contains("set status off"),
            "inner cmd: {}",
            inner_cmd
        );
    }

    #[test]
    #[cfg(windows)]
    fn wsl_session_environment_stays_in_argv() {
        let backend = ResolvedBackend::Tmux;
        let hostile = "quote\" & %PATH% !bang!\r\nnext".to_string();
        let (_, args) = backend
            .build_wsl_session_command(
                Some("Ubuntu"),
                "tm-12345678",
                "/home/user/project",
                None,
                &[("OKENA_PROJECT_NAME".to_string(), Some(hostile.clone()))],
            )
            .expect("WSL command");

        let env_index = args.iter().position(|arg| arg == "env").expect("env argv");
        assert_eq!(
            args.get(env_index + 1),
            Some(&format!("OKENA_PROJECT_NAME={hostile}"))
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_build_wsl_session_command_preserves_custom_argv() {
        let backend = ResolvedBackend::Tmux;
        let command_args = vec!["-lc".to_string(), "printf '%s' \"hello world\"".to_string()];
        let (_, args) = backend
            .build_wsl_session_command(
                Some("Ubuntu"),
                "tm-12345678",
                "/home/user/project",
                Some(SessionCommand::Program {
                    program: "/bin/bash",
                    args: &command_args,
                }),
                &[],
            )
            .unwrap();

        let inner_cmd = args.last().unwrap();
        assert!(
            inner_cmd.contains("'/bin/bash' '-lc' 'printf '\\''%s'\\'' \"hello world\"'"),
            "inner cmd: {inner_cmd}"
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_build_wsl_session_command_none() {
        let backend = ResolvedBackend::None;
        let result = backend.build_wsl_session_command(
            Some("Ubuntu"),
            "tm-12345678",
            "/home/user/project",
            None,
            &[],
        );
        assert!(result.is_none());
    }

    #[test]
    #[cfg(windows)]
    fn test_build_wsl_session_command_default_distro() {
        let backend = ResolvedBackend::Tmux;
        let result = backend.build_wsl_session_command(
            None, // default distro
            "tm-12345678",
            "/home/user/project",
            None,
            &[],
        );
        assert!(result.is_some());
        let (program, args) = result.unwrap();
        assert_eq!(program, "wsl.exe");
        // Should NOT contain -d flag when distro is None
        assert!(!args.contains(&"-d".to_string()));
        assert!(args.contains(&"--".to_string()));
    }
}
