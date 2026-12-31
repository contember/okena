# cli/ — Command-line interface

`okena <subcommand>` controls a running daemon over the remote HTTP API
(`crates/okena-remote-server/`). Both binaries compute `StartupArgs::parse` once
before startup bookkeeping. It extracts application profile/version options and
keeps the CLI tail untouched. The same result supplies `reject_unparsable_args()`
(before profile writes) and `try_handle_cli()` (after profile initialization).

The gate in `startup.rs` never decides on a flag: a relaunch may hand an older
binary a flag it does not know yet, and a word right after an unknown flag counts
as its value. Before the first command it drops `GUI_FLAGS` and their values.
A path (a dropped folder, `okena .`, or an existing non-subcommand name) selects
the GUI; profile flags after that path still work because relaunches append them.
Any other word selects clap, with every later argument preserved. Unknown commands
exit 2. `okena --profile work ls` selects `work`, while `--profile`, `--new-profile`,
`--list-profiles` and `--version` in `run`/`send`/Claude payloads never select
application startup behavior. `okena --version` and `okena -V` print the stable
`okena <version>` line; a subcommand has no version flag of its own.

When changing clap global flags, test `--version` and `-V` as the **first** payload
token of `run`, `send` and `claude prompt`, as well as after a program/text token.
A known flag can take precedence before a trailing positional has started, even
with `allow_hyphen_values`; do not propagate application version flags into payloads.

`claude-remote` is recognized at that command boundary, including after supported global
options. It resolves profiles read-only and exits 0 on parse failures.

`agent report` is also handled before startup bookkeeping. Outside a pane it
exits silently; inside one it resolves an existing profile without updating
`last_used`, reads a bounded identity event and reports through the existing
authenticated API. It always exits 0 and prints no stdout. `agent show` uses
the normal read-only CLI path to inspect the remembered conversation.

## Files

| File | Purpose |
|------|---------|
| `lib.rs` | CLI preflight/dispatch methods on `StartupArgs` + `dispatch(Cli)`. HTTP/token infra: `discover_server`, `ensure_token`, `api_get`/`api_post_json`/`api_action`, `CliConfig` load/save. |
| `agent.rs` | Native root-session hook reporting and read-only identity diagnostics; early fail-open hook gate. |
| `parser.rs` | clap `Cli` parser + `Command`/`*Cmd` subcommand enums. |
| `startup.rs` | Shared application/CLI boundary, `StartupArgs`, and `GUI_FLAGS`; subcommand names come from clap. |
| `resolve.rs` | Pure, unit-tested resolvers over a parsed `StateResponse`. No I/O. |
| `commands.rs` | Command implementations — build an `ActionRequest` JSON body, POST it, render the result. |
| `skill.md` | The agent skill, `include_str!`-embedded into `commands.rs` and emitted by `skill show` / written by `skill install`. Keep it concise — it's a reference, not a manual. |
| `register.rs` | First-use token registration (reads the local `remote_secret`). |
| `claude.rs` | `okena claude …`: follow and steer `claude` sessions over the Claude remote client routes (below). |
| `processes.rs` | `okena processes orphans [--kill] [--json]`: posts `sweep_processes` (`dry_run` unless `--kill`) and prints the daemon's candidates or kill outcomes; line formatting unit-tested in the file. See `docs/reference/process-sweep.md`. |
| `status.rs` | `okena status …`: project / worktree statuses, the board's columns and switch, status lanes (below). Pure resolvers unit-tested in the file. |
| `claude_remote.rs` | Hidden `claude-remote` subcommand run by `claude` itself (see below). |
| `bin/okena-cli.rs` | GPUI-free CLI binary for headless hosts (see below). |

## The headless binary

`cargo build -p okena-cli --bin okena-cli` builds the same subcommands without GPUI, for a
host that runs `okena-daemon` and no desktop app (a server, a container). Install it as
`okena` next to `okena-daemon`: the daemon runs that sibling for Claude Remote's hooks and
channel (`okena_bin_for_exe`, read once at daemon start). It resolves the profile like
`main.rs` (read-only for `claude-remote`), handles `--list-profiles` and `--new-profile`, and
exits 2 without touching the profile where the desktop binary would open a window.

There is no headless release asset yet, so the updater does not know this layout: `okena
update install` on such a host replaces a sibling `okena` with the release's desktop binary
(`install_sibling_if_present`), or aborts the update when that binary's validation fails
for want of GUI libraries. Update a headless host by rebuilding both binaries.

This crate takes `okena-workspace` and `okena-remote-server` with `default-features = false`
so the bin stays GPUI-free; CI gates it with `cargo tree -p okena-cli`. The desktop is
unaffected: the root package depends on both crates with their defaults, and feature
unification turns `gpui` back on in its build. Build the bin on its own (`-p okena-cli`),
never in one invocation with `-p okena`, or it links GPUI too.

## Addressing (agent-friendly)

- **Projects**: exact id, case-insensitive name, or absolute path (canonicalized).
- **Terminals**: a bare terminal id, `<project>/<name>`, or `<project>:<index>` (DFS order). Commands that address the terminal alone (`read`, `send`, `run`, `key`, `claude show/subagents/log/prompt/answer/interrupt`) use `resolve_terminal_id`, which also accepts a bare id from `live_terminal_ids` (the daemon's registry) that no layout lists; project-scoped ones (`term …`, `claude start`) use `resolve_terminal` and refuse such a pane with a message saying so. `<name>` matches a `terminal_names` entry first, then falls back to a terminal id scoped to that project (so the id `term ls` shows for unnamed terminals also works after the `/`). `<project>` may contain `/` (branch-named worktrees, absolute paths): every `/` split point is tried, and a filter that matches terminals under more than one split is an ambiguity error.
- **Windows** (`--window`): `"main"`, a full id, or a unique id prefix → resolved to the exact id put in the action's `window` field. The flag is `global` but only `project add/clone/show/hide/focus`, `worktree add`, `term focus/fullscreen`, `window layout` and `status lanes` honor it; `dispatch` warns when any other command receives it. It may come before or after the subcommand: the gate passes any flag that is not the GUI's to clap.
- **Layout `path`** for `term split`/`term tab` is resolved client-side from a terminal id (`resolve_terminal_path`), mirroring `okena_layout::LayoutNode::find_terminal_path` — agents never compute tree paths. `term tab` sends `in_group: false` (wrap-or-join, mirroring the UI), never `true` (which needs `path` to point at a Tabs node).

## Conventions

- Default output is tab-separated (grep/awk friendly); `--json` emits structured JSON. Commands that create things (`term new`, `term split`, `term tab`, `project add`, `worktree add`, `folder add`) print the new id(s) to stdout.
- `ls --json` emits a *structured overview* (windows with visible projects resolved to names + focus, and per-project hidden/git/terminals/layout) — not the raw state. Use `okena state` for the full raw dump.
- `key` accepts the named keys plus a generic `ctrl-<a-z>` chord (serialized as `{"Ctrl":"l"}` → `SpecialKey::Ctrl`). The named `ctrl-c/d/z` stay as dedicated variants for back-compat.
- `service start/stop/restart` validates the service name against the project up front (fail fast) instead of POSTing and polling for a status that never arrives.
- `run --wait` appends a completion marker (`OKENADONE_<pid>:<code>:END` via `printf`), polls `read_content` until it appears, prints the visible output (marker lines stripped) and exits with the command's status. The echoed command line carries the literal `%s`, so the digit-requiring match never false-positives on it. POSIX-shell + non-interactive only. Flags precede the terminal (trailing-var-arg).
- `skill show`/`install` are pure client-side (no server round-trip). `install` defaults to `~/.claude/skills/okena/SKILL.md` (`dirs::home_dir()`); `--project` writes `./.claude/skills/okena/SKILL.md`.
- `settings` and `theme` are **app-scoped** actions (`get_settings`/`set_settings`, `get_themes`/`get_theme`/`set_theme`/`save_custom_theme`). The daemon handles them in `okena-daemon-core/src/daemon_config.rs` (logic in `okena-app-core/src/remote_config.rs`) — NOT `execute_action`, which returns an error for them (exhaustiveness only). `settings set` deep-merges a dotted-key patch and re-deserializes the whole `AppSettings` (validation). `command list`/`command run` (`list_actions`/`invoke_action`) need the GUI action registry, which the daemon lacks: `list` is empty and `run` fails.
- `processes orphans` is a dry run unless `--kill` (`sweep_processes` defaults `dry_run` to `true` too, so a bare `okena action '{"action":"sweep_processes"}'` never kills). The count goes to stderr; stdout stays one line per process. The daemon selects (`okena-daemon-core/src/process_sweep.rs`); the CLI only renders.
- `window layout <columns|rows|grid>` posts `set_project_layout`; `--min-width`/`--min-height` first `set_settings` the app-wide `min_tile_width`/`min_tile_height` (100–4000, validated by clap). The daemon only validates the window and accepts any extra UUID, like `FocusTerminal`.
- **Desktop presentation goes through a push, not the daemon's state.** Each desktop owns its per-window hidden sets, fullscreen, layout mode and status lanes. `project show/hide` (and the `--hidden` follow-up of `project add/clone`), `term fullscreen` and `term focus`/`project focus` update the daemon's synthetic main window; after success the server pushes a one-shot request to every attached desktop, which applies it to the `--window` target or its active window (see `crates/okena-remote-server/src/CLAUDE.md`). `ls` lists the windows attached desktops declared (id, active, visible projects), else the daemon's synthetic main window; the rest of `ls` is the daemon's view.
- `status set/clear/get/lanes` take the project LAST and optional (like `service start <name> [project]`): omitted, it is the project of `$OKENA_TERMINAL_ID` (`resolve::project_of_terminal`, shared with `whoami`), never the focused one. `status ls <project>` lists the family (`resolve::project_family`: parent first, then its worktrees) in board order. Columns resolve by exact id, then case-insensitive name (two equal names → error naming the ids); `add`/`rename` refuse a blank or taken name so names stay addresses. Column edits read `status_board` from `get_settings`, apply the pure `StatusBoardSettings` edits (`okena-workspace/src/settings.rs`, shared with the settings editor) and write back the whole `columns` array plus `no_status_position` (a removal can shift it; `null` = last) via `set_settings` (arrays are replaced, not merged). `status lanes` posts `set_status_lanes` (`--overview`: `set_overview_status_lanes`, no project), a desktop presentation push like `window layout`. `status column no-status [color] [--position n]` prints `color<TAB>position` or `set_settings`-patches `status_board.no_status_color` / `no_status_position` (1-based board-order position in the CLI, 0-based column count in settings). `status ls` order follows that position (`board_rows`). `set`/`lanes` warn on stderr while `status_board.enabled` is off. `ls` prints `status: <column name>` per project (best-effort `get_settings`, only when some project has a status) and `status` in `--json`.
- `worktree add --wait/--layout/--name` sends `wait`, `layout`, `terminal_name` on `CreateWorktree`. With `wait` the daemon's background checkout task holds the request's reply and answers when the worktree is ready (`pending: false`, `terminal_id`, `terminal_ids` = layout terminals, no hook terminals) or rolled back (the Git error); `okena-transport` gives such a request the long-mutation timeout. The CLI prints `project_id`, `path` and `terminal_id`.
- `project add` sends `nest_worktree: true` unless `--top-level` or `--folder` (a worktree row cannot live in a folder); the field is left out when off, so `--top-level` works against a daemon that predates it. The daemon reads the repositories off the workspace lock (`worktree_placement` over `Workspace::worktree_parent_candidates`, the list worktree discovery uses too) and files a path in a linked git worktree under the local top-level project in the main checkout of the same repository (same common Git directory; the project at the same subdirectory, else the deepest one enclosing the path, else the first in sidebar order). The row keeps the path added, is labelled by its branch and runs no hooks, like `add_discovered_worktree`; `--name` then renames it. As a worktree row it is subject to the stale-checkout sweep and the remove-checkout close flow. It replies `parent_project_id`, or `not_nested` with the reason (no such project yet, a bare repository, a detached HEAD) for a linked worktree it added top-level; the CLI says which on stderr. `project set-parent <project> <parent>|--top-level` posts `set_project_parent`: only the rows change (worktree metadata, parent's `worktree_ids`, `project_order`/folder), the layout and its PTYs stay. It refuses a project outside a linked worktree, one of another repository, a parent that is itself a worktree or not the main checkout, and a project with worktrees of its own.
- `worktree add` on a branch checked out in another worktree fails before the optimistic row exists (`okena_git::branch_in_use`, read off the lock, and `Workspace::branch_in_use_message`; also without `--wait`), naming the checkout and the command that uses it instead: `project add <path>` for an untracked worktree, `project set-parent <id> <parent>` for one added top-level.
- `worktree add` lands the new worktree in one desktop window: the `--window` target (sent as `CreateWorktree.window`; the server pushes a `ProjectPlacementRequested` with the new id after success), else the first window showing its parent (main if none does) — `apply_initial_remote_project_visibility` in `okena-workspace/src/remote_apply.rs`.
- `update` uses the daemon-owned, loopback-only updater endpoints. `update revert` is non-interactive: `--dry-run` previews, `--yes` applies, `--keep-config` opts out of the exact config checkpoint, and `--restart` deliberately ends daemon-owned terminal sessions. `update install` drives the daemon from any state to `ReadyToRestart` (check → download → install; `Idle` 3 s after the check means `up-to-date`); It refuses a staged revert (a `ReadyToRestart` with `revert` set, or one whose version is older than the running one). `--restart` posts `/v1/update/restart` and reports before waiting for the replacement daemon, since the CLI's own pane may end with the old daemon: one `desktop<TAB>connection<TAB>windows` line per desktop the daemon asked to relaunch (stderr says when none is attached), then `restarted<TAB>version`; `--json` prints one `restarting` object with `daemon_pid` and `desktops` before the wait, and the exit code reports the wait. Progress stays off stdout; `--json` results remain parseable.
- `claude start`: `launch` refuses a connected pane and a non-shell foreground (`foreground_command`, probed by the hub only while unconnected; a foreground other than `claude` is re-probed for about 3 s first, `launch_once_settled`, since a fresh prompt's `git` holds it briefly), else types `claude` plus the arguments after `--` (a `run_command`; `claude_command` quotes each with `okena_core::shell::shell_quote`, POSIX only, plain ones stay bare; `check_claude_args` refuses control characters, and anything that needs quoting when `pane_shell` (resolved like the daemon: terminal, project, global `default_shell`) is not POSIX (`reads_posix_quoting`); the preload's guarded flags are deliberately not copied, a timeout names them instead) or resumes a waiting dialog (only without `--` arguments: the waiting claude's own are unknown; an `unknown` screen is refused, since a claude without Okena's hooks shows its own lists). Each poll is a `start_step`; a screen only a person answers (`is_blocking`: onboarding, bypass permissions, resume picker) ends start once polls have shown it for `BLOCKED_SETTLE` (2 s; a new claude's pane may still show one an exited claude left), an `unknown` one is waited out and named on timeout; a key goes out only when a fresh `read_content` still shows the dialog the session named (`startup_dialog_key`: arrow towards the confirming option, Enter on it), at most one per 700 ms. Ready = `channel_attached` (or `hooks_attached` with `claude_remote_channel` off, typed `get_settings`). `--wait` ends via `TurnProgress::observe` (seen busy or a reply after the prompt, then idle).
- `claude find <session>` reads `GET /v1/claude/sessions/{id}` and prints its `terminal_id` (`--json`: like `show --json`). `claude prompt --session <id>` sends `expect_session_id` (the server answers `409` for another session); `claude start` sends the session it connected to with its first prompt.
- `claude ls/show/subagents/log/prompt/answer` call the REST routes `/v1/claude/terminals/{id}/...` (`api_get`/`api_post_json`), not `ActionRequest`s; `interrupt` is the `send_special_key` Escape action. `ls` lists `claude_sessions` ∪ `claude_dialogs` from state. Errors print the daemon's plain-text body and exit 1. The `log` cursor is `<session_id>:<offset>`, because the daemon honors an offset only with the session it came from; text-mode records escape `\`, newline and tab so each entry stays one line.
- Action errors exit 1, except one containing `okena_core::api::TEARDOWN_UNVERIFIED` (a terminal's processes could not be verified as stopped), which exits `EXIT_RETRYABLE` (75, `EX_TEMPFAIL`): `action_error_exit_code` in `post_action`, `post_action_print_ids` and `action`.
- Every command maps to an `ActionRequest` snake_case tag (or `GET /v1/state`). Authentication is automatic on first use.
- `ensure_token` checks the cached `cli.json` token (`GET /v1/tokens`), or refreshes it through `POST /v1/refresh` once it is `TOKEN_REFRESH_AGE_SECS` old (the server's TTL is 14 days). Both the mint and the refresh label the token `CLI · <system>` for Settings, Devices. It mints a new token (`register()`) only on a 401: an unreachable daemon or an error status keeps the cached token, since each mint adds one to the server's bounded token store. Over the same-user Unix socket (no bearer needed) it neither checks nor refreshes. A due refresh runs under an exclusive lock on `cli.json.lock` (a separate file, since `cli.json` is replaced by rename) and re-reads `cli.json` once the lock is held, so concurrent commands refresh once and the rest use the stored token. Registration after a 401 or on first use (`register::register_replacing`, also used by `claude-remote`) takes the same lock and mints only when `cli.json` still holds the rejected token (or none), so concurrent commands register one token. A command waits at most `REFRESH_LOCK_WAIT` (10 s) for the lock, then proceeds without it. `cli.json` is written to a temp file and renamed, so a concurrent reader never sees it truncated.
- `claude-remote` is hidden from `--help`: Claude Code runs it, not people. `hook permission` long-polls `POST /v1/claude/hook/permission` and prints the daemon's answer when it is a non-empty object; `hook event` posts `/v1/claude/hook/event` (5 s timeout). Both exit 0 and print nothing to stdout on any failure — an error must never block or deny Claude. `channel` is an MCP stdio server: it always answers `protocolVersion` `2025-06-18` (the newer revision cannot send the unsolicited `notifications/claude/channel`), returns `-32601` for unknown requests (including Claude's `server/discover` probe), and after `notifications/initialized` long-polls `/v1/claude/channel/poll` for prompts. Empty polls that return in under 1 s back off like errors (two channel servers on one terminal must not hot-loop); the server exits 0 on stdin EOF or the first failed stdout write. Over the Unix socket no token is sent; over loopback TCP the cached `cli.json` token is sent without the `ensure_token()` pre-check (hooks run on every tool call), and `register()` runs only on a 401, followed by one retry. `main.rs` resolves the profile read-only for this subcommand and skips the start-up bookkeeping writes.
