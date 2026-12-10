pub mod agent;
pub mod claude;
pub mod claude_remote;
pub mod commands;
pub mod parser;
pub mod register;
pub mod resolve;
pub mod status;

use clap::Parser as _;
use okena_core::process::is_process_alive;
use okena_transport::client::{LocalEndpoint, RemoteConnectionConfig, TOKEN_REFRESH_AGE_SECS};
use okena_workspace::persistence::config_dir;
use parser::{
    AgentCmd, AiCmd, ClaudeCmd, ClaudeHookCmd, ClaudeRemoteCmd, Cli, Command, FolderCmd,
    PaletteCmd, ProjectCmd, ServiceCmd, SettingsCmd, SkillCmd, StatusCmd, StatusColumnCmd, TermCmd,
    ThemeCmd, UpdateCmd, WindowCmd, WorktreeCmd,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Top-level subcommand Claude Code runs as hooks and as an MCP channel server.
pub const CLAUDE_REMOTE_SUBCOMMAND: &str = "claude-remote";

/// CLI config stored in `~/.config/okena/cli.json`.
#[derive(Serialize, Deserialize)]
pub struct CliConfig {
    pub token: String,
    /// Id of a minted token; `/v1/refresh` does not report the new one's.
    #[serde(default)]
    pub token_id: Option<String>,
    /// When `token` was minted or last refreshed (Unix seconds).
    pub registered_at: u64,
}

/// Try to handle a CLI subcommand. Returns `Some(exit_code)` if a subcommand
/// was matched (caller should exit), or `None` to continue with GUI startup.
///
/// Gating: see [`cli_args`]. Unclaimed arguments (none, GUI flags such as
/// `--profile`, `--headless`, macOS' `-psn_…`, or a path dropped onto the app)
/// return `None` so GUI launch and profile handling in `main.rs` stay untouched.
pub fn try_handle_cli() -> Option<i32> {
    let args = cli_args(&std::env::args().collect::<Vec<_>>())?;
    match Cli::try_parse_from(&args) {
        Ok(cli) => Some(dispatch(cli)),
        Err(e) => Some(print_parse_error(&e)),
    }
}

/// Exit code for arguments the CLI claims but clap rejects (an unknown or
/// mistyped subcommand), after printing clap's message; `None` otherwise.
/// `main` calls this before it touches the profile, so a command an older
/// build does not know changes nothing on disk. `--help` and `--version` are
/// clap "errors" too and come out here with exit 0.
pub fn reject_unparsable_args() -> Option<i32> {
    let args = cli_args(&std::env::args().collect::<Vec<_>>())?;
    // `claude-remote` runs as Claude's hook and must exit 0 on any failure,
    // never block Claude; main gives it its own read-only path.
    if args.get(1).map(String::as_str) == Some(CLAUDE_REMOTE_SUBCOMMAND) {
        return None;
    }
    Cli::try_parse_from(&args)
        .err()
        .map(|e| print_parse_error(&e))
}

/// Whether this process's arguments are a CLI invocation rather than a GUI
/// launch (see [`cli_args`]). The headless `okena-cli` bin uses it to refuse a
/// GUI launch before it touches the profile.
pub fn is_cli_invocation() -> bool {
    cli_args(&std::env::args().collect::<Vec<_>>()).is_some()
}

fn print_parse_error(e: &clap::Error) -> i32 {
    // clap formats help/usage and version into the error; print it and use
    // exit code 2 for genuine parse errors (0 for --help/--version).
    let _ = e.print();
    match e.kind() {
        clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion => 0,
        _ => 2,
    }
}

/// The GUI's own flags and whether each takes a value: everything `main.rs`,
/// the daemon spawn and Okena's relaunches (restart, profile switch, revert)
/// pass to the binary. Only the profile flags also come as `--flag=value`.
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

/// The arguments for clap when `args` (as `std::env::args`, the program
/// first) are a CLI invocation, `None` when they launch the GUI.
///
/// Flags never decide on their own: a relaunch may pass an older binary a flag
/// it does not know yet (an update revert), and that must still start the
/// daemon or GUI. So a word right after an unknown flag counts as that flag's
/// value, and only the first word after that decides. A path (a folder
/// dropped onto the app, `okena .`, or a relative name that exists and is not
/// a subcommand) launches the GUI as before; any other word is the CLI's, so
/// an unknown or mistyped subcommand fails with clap's error and exit 2
/// instead of starting a second instance.
///
/// Only what comes before that word is filtered: the GUI's flags (main reads
/// the profile from them, so `okena --profile work ls` runs `ls` in profile
/// `work`), empty arguments and `-psn_…`. From the subcommand on, clap gets
/// every argument as it was, so the text `okena run`, `send` or `claude prompt`
/// pass on is never changed.
pub(crate) fn cli_args(args: &[String]) -> Option<Vec<String>> {
    let mut clap_args = vec![args.first().cloned().unwrap_or_else(|| "okena".into())];
    let mut after_unknown_flag = false;
    let mut rest = args.iter().skip(1);
    while let Some(arg) = rest.next() {
        if arg.is_empty() || arg.starts_with("-psn_") {
            after_unknown_flag = false;
            continue;
        }
        if let Some(takes_value) = gui_flag(arg) {
            if takes_value {
                rest.next();
            }
            after_unknown_flag = false;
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
            return None;
        }
        clap_args.push(arg.clone());
        clap_args.extend(rest.cloned());
        return Some(clap_args);
    }
    None
}

/// `Some(takes_a_separate_value)` when `arg` is one of [`GUI_FLAGS`]. Only
/// `--profile` also comes as `--profile=<id>`, the one form main reads.
fn gui_flag(arg: &str) -> Option<bool> {
    if let Some((name, _)) = arg.split_once('=') {
        return (name == "--profile").then_some(false);
    }
    GUI_FLAGS
        .iter()
        .find(|(name, _)| *name == arg)
        .map(|&(_, takes_value)| takes_value)
}

/// A path rather than a subcommand: subcommand names never contain a path
/// separator, and `.`, `..` or a Windows drive (`C:`) are paths on their own.
/// A bare name counts when it exists and is not a subcommand (`okena src`).
fn looks_like_path(arg: &str) -> bool {
    arg.contains('/')
        || arg.contains('\\')
        || arg == "."
        || arg == ".."
        || (arg.len() == 2 && arg.ends_with(':') && arg.as_bytes()[0].is_ascii_alphabetic())
        || (!is_subcommand(arg) && std::path::Path::new(arg).exists())
}

fn is_subcommand(name: &str) -> bool {
    use clap::CommandFactory as _;
    // `help` is generated by clap when the tree is built, not declared.
    name == "help" || Cli::command().find_subcommand(name).is_some()
}

/// Whether a command actually honors the global `--window` flag. Used only to
/// warn when `--window` is supplied to a command that ignores it (the flag is
/// global so clap accepts it everywhere, but most commands target a specific
/// terminal/project whose window is already implied).
fn command_uses_window(cmd: &Command) -> bool {
    match cmd {
        Command::Project { cmd } => matches!(
            cmd,
            ProjectCmd::Add { .. }
                | ProjectCmd::Clone { .. }
                | ProjectCmd::Show { .. }
                | ProjectCmd::Hide { .. }
                | ProjectCmd::Focus { .. }
        ),
        Command::Term { cmd } => {
            matches!(cmd, TermCmd::Focus { .. } | TermCmd::Fullscreen { .. })
        }
        Command::Worktree { cmd } => matches!(cmd, WorktreeCmd::Add { .. }),
        Command::Status { cmd } => matches!(cmd, StatusCmd::Lanes { .. }),
        Command::Window { .. } => true,
        Command::Cmd { cmd } => matches!(cmd, PaletteCmd::Run { .. }),
        _ => false,
    }
}

/// Dispatch a parsed [`Cli`] to the matching command implementation.
fn dispatch(cli: Cli) -> i32 {
    let window = cli.window.as_deref();
    if cli.window.is_some() && !command_uses_window(&cli.command) {
        eprintln!(
            "Warning: --window is ignored by this command. Only `project add/clone/show/hide/focus`, `worktree add`, `term focus/fullscreen`, `window layout` and `status lanes` honor it."
        );
    }
    match cli.command {
        Command::Agent { cmd } => match cmd {
            AgentCmd::Report { agent } => agent::cli_report(&agent),
            AgentCmd::Show { terminal } => agent::cli_show(&terminal),
        },
        Command::Pair => commands::cli_pair(),
        Command::Health { json } => commands::cli_health(json),
        Command::State => commands::cli_state(),
        Command::Action { json } => commands::cli_action(&json),
        Command::Services { project, json } => commands::cli_services(project.as_deref(), json),
        Command::Service { cmd } => match cmd {
            ServiceCmd::Start {
                name,
                project,
                json,
            } => commands::cli_service("start", &name, project.as_deref(), json),
            ServiceCmd::Stop {
                name,
                project,
                json,
            } => commands::cli_service("stop", &name, project.as_deref(), json),
            ServiceCmd::Restart {
                name,
                project,
                json,
            } => commands::cli_service("restart", &name, project.as_deref(), json),
        },
        Command::Usage { json } => commands::cli_usage(json),
        Command::Ai { cmd } => match cmd {
            AiCmd::Accounts { json } => commands::cli_ai_accounts(json),
        },
        Command::Whoami { json } => commands::cli_whoami(json),
        Command::Ls { json } => commands::cli_ls(json),
        Command::Window { cmd } => match cmd {
            WindowCmd::Layout {
                mode,
                min_width,
                min_height,
            } => commands::cli_window_layout(mode.mode(), min_width, min_height, window),
        },

        Command::Project { cmd } => match cmd {
            ProjectCmd::Add {
                path,
                name,
                hidden,
                folder,
                top_level,
            } => commands::cli_project_add(
                &path,
                name.as_deref(),
                hidden,
                folder.as_deref(),
                top_level,
                window,
            ),
            ProjectCmd::Clone {
                url,
                into,
                dir,
                name,
                hidden,
                folder,
            } => commands::cli_project_clone(
                &url,
                into.as_deref(),
                dir.as_deref(),
                name.as_deref(),
                hidden,
                folder.as_deref(),
                window,
            ),
            ProjectCmd::Rm { project } => commands::cli_project_rm(&project),
            ProjectCmd::Show { project } => commands::cli_project_show(&project, true, window),
            ProjectCmd::Hide { project } => commands::cli_project_show(&project, false, window),
            ProjectCmd::Rename { project, name } => commands::cli_project_rename(&project, &name),
            ProjectCmd::Color { project, color } => commands::cli_project_color(&project, &color),
            ProjectCmd::Focus { project } => commands::cli_project_focus(&project, window),
            ProjectCmd::SetParent {
                project,
                parent,
                top_level: _,
            } => commands::cli_project_set_parent(&project, parent.as_deref()),
        },

        Command::Worktree { cmd } => match cmd {
            WorktreeCmd::Add {
                project,
                branch,
                new_branch,
                wait,
                layout,
                name,
            } => commands::cli_worktree_add(
                &project,
                &branch,
                new_branch,
                window,
                commands::WorktreeAddOptions {
                    wait,
                    layout: layout.map(Into::into),
                    terminal_name: name,
                },
            ),
            WorktreeCmd::Rm { worktree, force } => commands::cli_worktree_rm(&worktree, force),
        },

        Command::Folder { cmd } => match cmd {
            FolderCmd::Add { name } => commands::cli_folder_add(&name),
            FolderCmd::Rm { folder } => commands::cli_folder_rm(&folder),
            FolderCmd::Rename { folder, name } => commands::cli_folder_rename(&folder, &name),
        },

        Command::Status { cmd } => match cmd {
            StatusCmd::Ls { project, json } => status::cli_status_ls(project.as_deref(), json),
            StatusCmd::Get { project, json } => status::cli_status_get(project.as_deref(), json),
            StatusCmd::Set { column, project } => {
                status::cli_status_set(&column, project.as_deref())
            }
            StatusCmd::Clear { project } => status::cli_status_clear(project.as_deref()),
            StatusCmd::Lanes {
                state,
                project,
                overview,
            } => status::cli_status_lanes(state, project.as_deref(), overview, window),
            StatusCmd::Enable => status::cli_status_enable(true),
            StatusCmd::Disable => status::cli_status_enable(false),
            StatusCmd::Column { cmd } => match cmd {
                StatusColumnCmd::Ls { json } => status::cli_status_column_ls(json),
                StatusColumnCmd::Add { name, color } => {
                    status::cli_status_column_add(&name, color.as_deref())
                }
                StatusColumnCmd::Rename { column, name } => {
                    status::cli_status_column_rename(&column, &name)
                }
                StatusColumnCmd::Color { column, color } => {
                    status::cli_status_column_color(&column, &color)
                }
                StatusColumnCmd::Move { column, position } => {
                    status::cli_status_column_move(&column, position)
                }
                StatusColumnCmd::Rm { column } => status::cli_status_column_rm(&column),
                StatusColumnCmd::NoStatus { color, position } => {
                    status::cli_status_column_no_status(color.as_deref(), position)
                }
            },
        },

        Command::Term { cmd } => match cmd {
            TermCmd::Ls { project, json } => commands::cli_term_ls(project.as_deref(), json),
            TermCmd::New { project } => commands::cli_term_new(&project),
            TermCmd::Close { terminal } => commands::cli_term_close(&terminal),
            TermCmd::Focus { terminal } => commands::cli_term_focus(&terminal, window),
            TermCmd::Rename { terminal, name } => commands::cli_term_rename(&terminal, &name),
            TermCmd::Split {
                terminal,
                direction,
            } => commands::cli_term_split(&terminal, &direction),
            TermCmd::Tab { terminal } => commands::cli_term_tab(&terminal),
            TermCmd::Minimize { terminal } => commands::cli_term_minimize(&terminal),
            TermCmd::Fullscreen { terminal, off } => {
                commands::cli_term_fullscreen(&terminal, off, window)
            }
        },

        Command::Send { terminal, text } => commands::cli_send(&terminal, &text),
        Command::Run {
            wait,
            timeout,
            terminal,
            command,
        } => commands::cli_run(&terminal, &command, wait, timeout),
        Command::Key { terminal, key } => commands::cli_key(&terminal, &key),
        Command::Read {
            terminal,
            scrollback,
            json,
        } => commands::cli_read(&terminal, scrollback, json),

        Command::Skill { cmd } => match cmd {
            SkillCmd::Show => commands::cli_skill_show(),
            SkillCmd::Install { user, project } => commands::cli_skill_install(user, project),
        },

        Command::Settings { cmd } => match cmd {
            SettingsCmd::Show { key } => commands::cli_settings_show(key.as_deref()),
            SettingsCmd::Schema => commands::cli_settings_schema(),
            SettingsCmd::Set { key, value } => commands::cli_settings_set(&key, &value),
        },
        Command::Theme { cmd } => match cmd {
            ThemeCmd::List { json } => commands::cli_theme_list(json),
            ThemeCmd::Show { id } => commands::cli_theme_show(id.as_deref()),
            ThemeCmd::Set { id } => commands::cli_theme_set(&id),
            ThemeCmd::Save {
                id,
                json,
                no_activate,
            } => commands::cli_theme_save(&id, json.as_deref(), !no_activate),
        },
        Command::Cmd { cmd } => match cmd {
            PaletteCmd::List { json } => commands::cli_command_list(json),
            PaletteCmd::Run { name } => commands::cli_command_run(&name, window),
        },
        Command::Update { cmd } => match cmd {
            UpdateCmd::Status { json } => commands::cli_update_status(json),
            UpdateCmd::List { json, quiet } => commands::cli_update_list(json, quiet),
            UpdateCmd::Install { restart, json } => commands::cli_update_install(restart, json),
            UpdateCmd::Revert {
                version,
                keep_config,
                dry_run,
                yes,
                restart,
                json,
            } => commands::cli_update_revert(&version, keep_config, dry_run, yes, restart, json),
        },
        Command::Claude { cmd } => match cmd {
            ClaudeCmd::Ls { json } => claude::cli_ls(json),
            ClaudeCmd::Start {
                terminal,
                prompt_file,
                trust,
                wait,
                timeout,
                wait_timeout,
                json,
                claude_args,
            } => claude::cli_start(
                &terminal,
                prompt_file.as_deref(),
                trust,
                wait.then(|| std::time::Duration::from_secs(wait_timeout)),
                timeout,
                json,
                &claude_args,
            ),
            ClaudeCmd::Show { terminal, json } => claude::cli_show(&terminal, json),
            ClaudeCmd::Find { session, json } => claude::cli_find(&session, json),
            ClaudeCmd::Subagents { terminal, json } => claude::cli_subagents(&terminal, json),
            ClaudeCmd::Log {
                terminal,
                cursor,
                before,
                agent,
                json,
            } => claude::cli_log(
                &terminal,
                cursor.as_deref(),
                before.as_deref(),
                agent.as_deref(),
                json,
            ),
            ClaudeCmd::Prompt {
                terminal,
                session,
                text,
            } => claude::cli_prompt(&terminal, session.as_deref(), &text),
            ClaudeCmd::Answer {
                terminal,
                dialog,
                decision,
                always,
                message,
                answers,
            } => claude::cli_answer(
                &terminal,
                &dialog,
                decision,
                always,
                message.as_deref(),
                answers.as_deref(),
            ),
            ClaudeCmd::Interrupt { terminal } => claude::cli_interrupt(&terminal),
        },
        Command::ClaudeRemote { cmd } => match cmd {
            ClaudeRemoteCmd::Hook { cmd } => match cmd {
                ClaudeHookCmd::Permission => claude_remote::cli_hook_permission(),
                ClaudeHookCmd::Event => claude_remote::cli_hook_event(),
            },
            ClaudeRemoteCmd::Channel => claude_remote::cli_channel(),
        },
    }
}

// ── Helpers ─────────────────────────────────────────────────────────────────

fn cli_config_path() -> PathBuf {
    config_dir().join("cli.json")
}

fn load_cli_config() -> Option<CliConfig> {
    let data = std::fs::read_to_string(cli_config_path()).ok()?;
    serde_json::from_str(&data).ok()
}

fn save_cli_config(config: &CliConfig) -> Result<(), String> {
    let path = cli_config_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Failed to create config dir: {e}"))?;
    }
    let json =
        serde_json::to_string_pretty(config).map_err(|e| format!("Failed to serialize: {e}"))?;
    // Write and rename, so a concurrent reader (a `claude-remote` hook) never
    // sees a truncated file and registers a token of its own.
    let temp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    // A leftover from a crashed run with the same pid may have any mode.
    let _ = std::fs::remove_file(&temp);
    write_private_file(&temp, json.as_bytes())
        .and_then(|()| std::fs::rename(&temp, &path))
        .map_err(|e| {
            let _ = std::fs::remove_file(&temp);
            format!("Failed to write cli.json: {e}")
        })
}

/// Create `path` (it must not exist) readable by the owner only, before any
/// byte of the bearer token is written to it.
fn write_private_file(path: &std::path::Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(contents)?;
    file.sync_all()
}

/// A running Okena instance discovered from `remote.json`.
pub(crate) struct DiscoveredServer {
    pub host: String,
    pub port: u16,
    tls: bool,
    local_endpoint: Option<LocalEndpoint>,
}

impl DiscoveredServer {
    /// Whether [`Self::client_and_url`] connects over the same-user Unix
    /// socket, which the server authorizes without a bearer token.
    pub fn uses_unix_socket(&self) -> bool {
        cfg!(unix) && matches!(self.local_endpoint, Some(LocalEndpoint::UnixSocket { .. }))
    }

    pub fn client_and_url(
        &self,
        path: &str,
    ) -> Result<(reqwest::blocking::Client, String), String> {
        #[cfg(unix)]
        if let Some(LocalEndpoint::UnixSocket { path: socket_path }) = &self.local_endpoint {
            let client = reqwest::blocking::Client::builder()
                .unix_socket(socket_path.as_str())
                .build()
                .map_err(|e| format!("Cannot initialise Unix socket client: {e}"))?;
            return Ok((client, format!("http://okena.local{path}")));
        }

        let client = okena_transport::client::tls::build_blocking_reqwest_client(
            self.tls,
            None,
            okena_transport::client::tls::new_observed(),
            std::time::Duration::from_secs(10),
        )?;
        let scheme = if self.tls { "https" } else { "http" };
        Ok((
            client,
            format!("{scheme}://{}:{}{path}", self.host, self.port),
        ))
    }
}

/// Discover a running Okena instance by reading `remote.json`.
fn discover_server() -> Result<DiscoveredServer, String> {
    let path = config_dir().join("remote.json");
    let data =
        std::fs::read_to_string(&path).map_err(|_| "Okena is not running (no remote.json).")?;
    let json: serde_json::Value =
        serde_json::from_str(&data).map_err(|_| "Invalid remote.json.")?;

    let port = json
        .get("port")
        .and_then(|v| v.as_u64())
        .ok_or("Missing port in remote.json.")
        .and_then(|port| u16::try_from(port).map_err(|_| "Invalid port in remote.json."))?;
    let host = json
        .get("local_host")
        .and_then(|v| v.as_str())
        .filter(|host| !host.is_empty())
        .unwrap_or("127.0.0.1")
        .to_string();
    let local_endpoint = json
        .get("local_endpoint")
        .and_then(|value| serde_json::from_value::<LocalEndpoint>(value.clone()).ok());
    let tls = json
        .get("tls")
        .and_then(|value| value.as_bool())
        .unwrap_or(false);

    let pid = json.get("pid").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    if pid != 0 && !is_process_alive(pid) {
        return Err("Okena is not running (stale remote.json).".to_string());
    }

    Ok(DiscoveredServer {
        host,
        port,
        tls,
        local_endpoint,
    })
}

/// Ensure we have a valid token, registering one on first use.
/// Returns the bearer token string.
///
/// A new token is minted only when the server rejects the cached one (401).
/// Each mint adds a token to the server's bounded store, so an unreachable
/// daemon or a server error keeps the cached token.
fn ensure_token() -> Result<String, String> {
    let Some(config) = load_cli_config() else {
        return register::register();
    };
    let server = discover_server()?;
    let now = unix_now();
    match check_cli_token(&server, &config, now) {
        CliTokenStatus::Keep => Ok(config.token),
        CliTokenStatus::Refreshed(token) => {
            // The cached token stays valid until its own expiry, so a failed
            // save only means the next command refreshes again.
            if let Err(error) = save_cli_config(&CliConfig {
                token: token.clone(),
                token_id: None,
                registered_at: now,
            }) {
                eprintln!("Warning: could not save the refreshed CLI token: {error}");
            }
            Ok(token)
        }
        CliTokenStatus::Rejected => register::register(),
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// What the server said about the cached CLI token.
#[derive(Debug, PartialEq)]
enum CliTokenStatus {
    /// Accepted, or the server could not tell (unreachable, an error status).
    Keep,
    /// Exchanged for this token through `POST /v1/refresh`.
    Refreshed(String),
    /// Rejected as invalid or expired (401).
    Rejected,
}

/// Validate the cached token; one older than `TOKEN_REFRESH_AGE_SECS` is
/// refreshed instead (the refresh validates it too), so a CLI used at least
/// every two weeks never runs into the server's token TTL.
fn check_cli_token(server: &DiscoveredServer, config: &CliConfig, now: u64) -> CliTokenStatus {
    // The same-user socket needs no bearer token: refreshing one there would
    // only add tokens to the server's bounded store.
    if server.uses_unix_socket() {
        return CliTokenStatus::Keep;
    }
    let refresh_due = now.saturating_sub(config.registered_at) >= TOKEN_REFRESH_AGE_SECS as u64;
    let path = if refresh_due {
        "/v1/refresh"
    } else {
        "/v1/tokens"
    };
    let Ok((client, url)) = server.client_and_url(path) else {
        return CliTokenStatus::Keep;
    };
    let request = if refresh_due {
        client.post(&url)
    } else {
        client.get(&url)
    };
    let Ok(response) = request
        .bearer_auth(&config.token)
        .timeout(std::time::Duration::from_secs(5))
        .send()
    else {
        return CliTokenStatus::Keep;
    };
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        return CliTokenStatus::Rejected;
    }
    if !refresh_due || !response.status().is_success() {
        return CliTokenStatus::Keep;
    }

    #[derive(Deserialize)]
    struct RefreshResponse {
        token: String,
    }
    match response.json::<RefreshResponse>() {
        Ok(refreshed) => CliTokenStatus::Refreshed(refreshed.token),
        Err(_) => CliTokenStatus::Keep,
    }
}

fn api_get(path: &str, token: &str) -> Result<String, String> {
    api_request(path, token, None)
}

/// POST a JSON body to a REST route (not an `ActionRequest`).
fn api_post_json(path: &str, token: &str, body: &serde_json::Value) -> Result<String, String> {
    api_request(path, token, Some(body))
}

/// GET `path`, or POST `body` to it. A failure carries the server's plain-text
/// error body, so callers can show the daemon's reason.
fn api_request(
    path: &str,
    token: &str,
    body: Option<&serde_json::Value>,
) -> Result<String, String> {
    let server = discover_server()?;
    let (client, url) = server.client_and_url(path)?;
    let request = match body {
        Some(body) => client.post(&url).json(body),
        None => client.get(&url),
    };
    let resp = request
        .header("Authorization", format!("Bearer {}", token))
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .map_err(|e| format!("Request failed: {e}"))?;

    let status = resp.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err("Token expired or revoked. Delete ~/.config/okena/cli.json and retry.".into());
    }
    if !status.is_success() {
        let message = resp.text().unwrap_or_default();
        let message = message.trim();
        return Err(if message.is_empty() {
            format!("Server returned {status}")
        } else {
            format!("Server returned {status}: {message}")
        });
    }

    resp.text().map_err(|e| format!("Failed to read body: {e}"))
}

fn api_action(token: &str, body: &str) -> Result<String, String> {
    let server = discover_server()?;
    let action: okena_core::api::ActionRequest =
        serde_json::from_str(body).map_err(|e| format!("Invalid action: {e}"))?;
    let config = RemoteConnectionConfig {
        id: okena_transport::client::LOCAL_DAEMON_CONNECTION_ID.to_string(),
        name: "Local daemon".to_string(),
        host: server.host,
        port: server.port,
        saved_token: Some(token.to_string()),
        token_obtained_at: None,
        tls: server.tls,
        pinned_cert_sha256: None,
        local_endpoint: server.local_endpoint,
    };
    match okena_transport::remote_action::RemoteActionClient::new(config, token.to_string())
        .post_action(action)?
    {
        Some(value) => {
            serde_json::to_string(&value).map_err(|e| format!("Failed to serialize response: {e}"))
        }
        None => Ok(String::new()),
    }
}

#[cfg(test)]
mod gate_tests {
    use super::{cli_args, is_subcommand};

    fn claimed(args: &[&str]) -> Option<Vec<String>> {
        let args: Vec<String> = std::iter::once("okena")
            .chain(args.iter().copied())
            .map(String::from)
            .collect();
        cli_args(&args)
    }

    #[test]
    fn the_gui_keeps_no_arguments_its_flags_and_paths() {
        for args in [
            &[][..],
            &["--profile", "work"],
            &["--profile=work"],
            &["--new-profile", "x"],
            &["--list-profiles"],
            &["--headless", "--ui-owned"],
            &["--listen", "0.0.0.0", "--remote"],
            &["--await-pid", "123"],
            &[
                "--complete-config-restore",
                "--revert-target-exe",
                "/opt/okena",
            ],
            &["-psn_0_1234567"],
            &[""],
            // A folder dropped onto the app, or `okena .` from a shell.
            &["C:\\projects\\site"],
            &["C:"],
            &["/Users/u/projects/site"],
            &["."],
            &["--profile", "work", "~/projects/site"],
            // Flags never decide: an older binary relaunched with a newer
            // flag still starts, with or without a value.
            &[
                "--headless",
                "--ui-owned",
                "--added-later",
                "--await-pid",
                "7",
            ],
            &["--headless", "--ui-owned", "--handoff-port", "4242"],
            &["--jsno"],
            &["--jsno", "ls"],
            &["--listen=0.0.0.0"],
            &["--new-profile=work"],
            // A relative name that exists and is not a subcommand.
            &["src"],
        ] {
            assert_eq!(claimed(args), None, "{args:?}");
        }
    }

    #[test]
    fn everything_else_is_the_clis_after_the_gui_flags() {
        let expect = |args: &[&str], clap: &[&str]| {
            let clap: Vec<String> = clap.iter().map(|s| s.to_string()).collect();
            assert_eq!(claimed(args), Some(clap), "{args:?}");
        };
        expect(&["ls"], &["okena", "ls"]);
        expect(
            &["claude", "ls", "--json"],
            &["okena", "claude", "ls", "--json"],
        );
        expect(&["help"], &["okena", "help"]);
        expect(&["-h"], &["okena", "-h"]);
        // Profile flags select the profile (main reads them) and are not clap's.
        expect(&["--profile", "work", "ls"], &["okena", "ls"]);
        expect(&["--profile=work", "frobnicate"], &["okena", "frobnicate"]);
        // Other flags go to clap with the subcommand: it knows `--window` and
        // rejects a typo. A word right after one is its value.
        expect(
            &["--window", "main", "term", "focus", "x"],
            &["okena", "--window", "main", "term", "focus", "x"],
        );
        expect(&["--jsno", "x", "ls"], &["okena", "--jsno", "x", "ls"]);
        // Unknown subcommands are claimed, so clap can reject them.
        expect(&["claud", "ls"], &["okena", "claud", "ls"]);
        // From the subcommand on nothing is filtered: command text stays whole.
        expect(
            &["run", "t1", "ssh", "--remote", "host"],
            &["okena", "run", "t1", "ssh", "--remote", "host"],
        );
        expect(
            &["--profile", "w", "settings", "set", "font_family", ""],
            &["okena", "settings", "set", "font_family", ""],
        );
        expect(
            &["ls", "--profile", "work"],
            &["okena", "ls", "--profile", "work"],
        );
        // A subcommand wins over a same-named folder in the working directory.
        expect(&["state"], &["okena", "state"]);
    }

    #[test]
    fn clap_rejects_what_the_gate_claims_but_does_not_know() {
        use clap::Parser;
        for args in [&["frobnicate"][..], &["--jsno", "x", "ls"]] {
            let clap_args = claimed(args).unwrap();
            let error = match crate::parser::Cli::try_parse_from(&clap_args) {
                Ok(_) => panic!("{args:?} must not parse"),
                Err(error) => error,
            };
            assert_eq!(error.exit_code(), 2, "{args:?}");
        }
        let window = claimed(&["--window", "main", "term", "focus", "x"]).unwrap();
        assert!(crate::parser::Cli::try_parse_from(&window).is_ok());
    }

    #[test]
    fn help_is_a_subcommand_even_next_to_a_help_folder() {
        assert!(is_subcommand("help"));
        assert!(is_subcommand("ls"));
        assert!(!is_subcommand("src"));
    }
}

#[cfg(test)]
mod token_tests {
    use super::*;
    use std::io::{Read as _, Write as _};

    const NOW: u64 = 1_800_000_000;

    /// Answers one request with `status` and `body`; returns the request head.
    fn serve_once(status: &str, body: &str) -> (u16, std::thread::JoinHandle<String>) {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let response = format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0_u8; 1024];
            loop {
                let read = stream.read(&mut buffer).unwrap();
                request.extend_from_slice(&buffer[..read]);
                if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    stream.write_all(response.as_bytes()).unwrap();
                    return String::from_utf8(request[..end].to_vec())
                        .unwrap()
                        .to_ascii_lowercase();
                }
            }
        });
        (port, server)
    }

    fn server(port: u16) -> DiscoveredServer {
        DiscoveredServer {
            host: "127.0.0.1".to_string(),
            port,
            tls: false,
            local_endpoint: None,
        }
    }

    fn config(age_secs: u64) -> CliConfig {
        CliConfig {
            token: "cached-token".to_string(),
            token_id: Some("id".to_string()),
            registered_at: NOW - age_secs,
        }
    }

    const RECENT: u64 = 3600;
    const OLD: u64 = TOKEN_REFRESH_AGE_SECS as u64;

    #[test]
    fn a_recent_accepted_token_is_kept_without_a_refresh() {
        let (port, request) = serve_once("200 OK", "[]");
        let status = check_cli_token(&server(port), &config(RECENT), NOW);
        assert_eq!(status, CliTokenStatus::Keep);
        let head = request.join().unwrap();
        assert!(head.starts_with("get /v1/tokens "), "{head}");
        assert!(
            head.contains("authorization: bearer cached-token"),
            "{head}"
        );
    }

    #[test]
    fn an_old_token_is_refreshed() {
        let (port, request) = serve_once("200 OK", r#"{"token":"new-token","expires_in":1209600}"#);
        let status = check_cli_token(&server(port), &config(OLD), NOW);
        assert_eq!(status, CliTokenStatus::Refreshed("new-token".to_string()));
        let head = request.join().unwrap();
        assert!(head.starts_with("post /v1/refresh "), "{head}");
        assert!(
            head.contains("authorization: bearer cached-token"),
            "{head}"
        );
    }

    #[test]
    fn only_a_401_rejects_the_token() {
        for age in [RECENT, OLD] {
            let (port, request) = serve_once("401 Unauthorized", r#"{"error":"invalid"}"#);
            let status = check_cli_token(&server(port), &config(age), NOW);
            assert_eq!(status, CliTokenStatus::Rejected, "age {age}");
            request.join().unwrap();
        }
    }

    #[test]
    fn a_server_error_keeps_the_token() {
        for age in [RECENT, OLD] {
            let (port, request) = serve_once("503 Service Unavailable", "");
            let status = check_cli_token(&server(port), &config(age), NOW);
            assert_eq!(status, CliTokenStatus::Keep, "age {age}");
            request.join().unwrap();
        }
    }

    #[test]
    fn an_unreachable_daemon_keeps_the_token() {
        let port = {
            let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            listener.local_addr().unwrap().port()
        };
        for age in [RECENT, OLD] {
            let status = check_cli_token(&server(port), &config(age), NOW);
            assert_eq!(status, CliTokenStatus::Keep, "age {age}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_private_file_is_owner_only_from_creation_and_never_reused() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!(
            "okena-cli-private-file-{}-{:?}.tmp",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&path);

        write_private_file(&path, b"secret").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(std::fs::read(&path).unwrap(), b"secret");

        let error = write_private_file(&path, b"other").unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        std::fs::remove_file(&path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_unix_socket_keeps_an_old_token_without_a_request() {
        let server = DiscoveredServer {
            host: "127.0.0.1".to_string(),
            port: 1,
            tls: false,
            local_endpoint: Some(LocalEndpoint::UnixSocket {
                path: "/nonexistent/okena.sock".to_string(),
            }),
        };
        assert_eq!(
            check_cli_token(&server, &config(OLD), NOW),
            CliTokenStatus::Keep
        );
    }

    #[test]
    fn a_config_without_a_token_id_still_loads() {
        let config: CliConfig = serde_json::from_str(r#"{"token":"t","registered_at":1}"#).unwrap();
        assert_eq!(config.token_id, None);
        let config: CliConfig =
            serde_json::from_str(r#"{"token":"t","token_id":"id","registered_at":1}"#).unwrap();
        assert_eq!(config.token_id.as_deref(), Some("id"));
    }
}
