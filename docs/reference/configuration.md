# Okena Configuration Guide

Okena stores all configuration files in your system's config directory (resolved via the `dirs` crate):

| Platform | Path |
|----------|------|
| macOS | `~/Library/Application Support/okena/` |
| Linux | `~/.config/okena/` |
| Windows | `%APPDATA%\okena\` |

The directory contains:

```
<config-dir>/okena/
  settings.json        # App settings (fonts, theme, shell, etc.)
  keybindings.json     # Custom keyboard shortcuts
  workspace.json       # Project layouts and terminal state (auto-managed)
  themes/              # Custom theme JSON files
    example-theme.json
  usage-history/       # Append-only usage limit samples (shared across profiles)
    claude.jsonl
    codex.jsonl
    grok.jsonl
```

---

## Usage limit history

The daemon's usage poller appends each successful Claude, Codex, and Grok usage
fetch to `usage-history/claude.jsonl`, `usage-history/codex.jsonl`, and
`usage-history/grok.jsonl` under the config
directory above. These files are shared across Okena profiles. Collection runs
while the provider's extension is enabled, normally every five minutes; opening a
popover can trigger an earlier fetch. Unchanged values are recorded too. Failed requests and
responses without recognized limits do not add samples.

Each line is a versioned JSON object with `version: 1`, `recorded_at`, `provider`,
`source`, `plan`, and `limits`. Each limit has `name`, `used_percent`,
`window_seconds`, and nullable `reset_at`. Timestamps are Unix epoch seconds in
UTC. `source` identifies the Codex account, the Claude credential directory, or the
Grok user id; tokens are not stored. Claude account changes within the same credential
directory cannot be distinguished by this source identifier.

For charting, group by provider, source, and limit name; use `recorded_at` for the
time axis and `reset_at` to distinguish quota windows. Claude includes session,
weekly, and model-specific weekly limits; Codex includes primary, secondary,
and code-review limits; Grok includes included credits and, when enabled,
on-demand credits. Paid credits are not included. History persists across
restarts and has no automatic retention cutoff. A write error is logged without
interrupting the usage display.

Each limit row also shows a compact history chart for its current window. The
horizontal axis spans `reset_at - window_seconds` through `reset_at`; the vertical
axis stays at 0–100%. Only measurements from the same source, limit, reset, and
window length are used. Reset matching tolerates differences below one second
because provider timestamps can jitter between fetches. Weekly charts use the
same working-day compression as the progress bar, including collapsed off-days.
The vertical time marker and
grid align with the bar; the faint diagonal represents even consumption.

Measurements are joined by straight lines with a light area fill. Gaps longer
than 15 minutes use a dashed line. There is no extrapolation before the first
measurement or after the last one. The endpoint marks the latest measurement;
hovering shows an interpolated value. Empty windows show "Collecting history",
and a single measurement appears as a dot. History is loaded on the background
fetch worker, not while rendering; malformed records and unknown schema versions
are skipped.

Click a day/hour section in the full-period chart to zoom into its nearest
growth block. Sections with growth highlight on hover and show the target time
range in a tooltip; empty sections do not zoom. Flat time before and after growth
is trimmed. Short plateaus stay inside a block, but an hour without growth,
a measurement gap over an hour, or a decrease separates blocks. Continuous
growth is split into blocks of at most 24 hours, independent of calendar midnight.

The zoomed percentage axis fits the selected block with padding and a minimum
span of 10 percentage points. Its scale, start/end times, and usage change are
shown below the chart. Zoom uses elapsed wall-clock time, including off-days,
and hides the full-period pace diagonal and time marker. **Full period** restores
alignment with the progress bar. The selected block is kept per limit and per
window for the lifetime of the widget and extends as new measurements arrive,
up to the block boundary. The bar and persisted history are unaffected.

## settings.json

The main configuration file. Okena creates it with defaults on first launch. You can edit it by hand or use the in-app settings panel (`Cmd+,` / `Ctrl+,`). To open the raw file, press `Cmd+Alt+,` / `Ctrl+Alt+,`.

If the file contains invalid JSON, Okena recovers as many fields as possible and falls back to defaults for the rest.

### Full Example

```json
{
  "version": 1,
  "theme_mode": "Dark",
  "font_family": "JetBrains Mono",
  "font_size": 14.0,
  "ui_font_size": 13.0,
  "file_font_size": 12.0,
  "line_height": 1.3,
  "cursor_style": "Block",
  "cursor_blink": false,
  "scrollback_lines": 10000,
  "default_shell": "Default",
  "show_shell_selector": false,
  "auto_hide_single_terminal_header": false,
  "show_terminal_name_when_inactive": false,
  "show_active_terminal_title": false,
  "session_backend": "Auto",
  "auto_resume_agent_sessions": false,
  "expand_terminal_list_on_open": false,
  "file_opener": "",
  "close_file_viewer_on_open_externally": false,
  "show_focused_border": false,
  "sidebar": {
    "is_open": false,
    "auto_hide": false,
    "width": 250,
    "remote_layout": "mixed",
    "host_stats": "off"
  },
  "remote_server_enabled": false,
  "remote_listen_address": "127.0.0.1",
  "claude_code_integration": false,
  "codex_integration": false,
  "auto_update_enabled": true,
  "diff_view_mode": "Unified",
  "diff_ignore_whitespace": false,
  "diff_wrap_lines": false,
  "idle_timeout_secs": 0,
  "min_column_width": 400,
  "min_tile_width": 600,
  "min_tile_height": 300,
  "hooks": {},
  "worktree": {
    "path_template": "../{repo}-wt/{branch}",
    "default_merge": false,
    "default_stash": false,
    "default_fetch": true,
    "default_push": false,
    "default_delete_branch": false,
    "auto_track": false,
    "auto_track_ignore": [".claude/worktrees/agent-*"]
  }
}
```

### Settings Reference

#### Appearance

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `theme_mode` | string | `"Auto"` | Theme to use. Values: `"Auto"`, `"Dark"`, `"Light"`, `"PastelDark"`, `"HighContrast"`, `"Custom"` |
| `font_family` | string | `"JetBrains Mono"` | Terminal font family |
| `font_size` | float | `14.0` | Terminal font size (8.0 - 48.0) |
| `ui_font_size` | float | `13.0` | Font size for panels and dialogs (8.0 - 24.0) |
| `file_font_size` | float | `12.0` | Font size for file/diff viewer (8.0 - 24.0) |
| `line_height` | float | `1.3` | Line height multiplier (1.0 - 3.0) |
| `show_focused_border` | bool | `false` | Show a border around the focused terminal |
| `hide_projects_without_terminals` | bool | `false` | Leave unpinned projects with no terminal out of a focused project's group of columns, e.g. once their last terminal closes. The sidebar still lists them, selecting one shows it with Start Terminal, and the per-window hidden set is unchanged. The Projects overview's cards are not affected. Desktop only |
| `show_whats_new_after_update` | bool | `true` | On the first start after an update, post a one-time toast whose button opens What's New (also in the View menu on macOS, the title-bar menu, the About dialog and the command palette: *What's New*) |
| `agent_panel_pins` | string[] | `["studio"]` | Agent session panel actions shown as buttons beside its ⋯ menu, by id: `studio`, `resume`, `start`, `stop`, `close`, `delete`; at most three. Set from the menu: each row's pin toggles it. A pinned action that does not apply to a session right now (Stop on a stopped agent) is left out of its row. Desktop only |
| `whats_new_seen_version` | string | *(absent)* | The last version the app recorded as seen. Written by the app on the first start, when it posts the toast after an update, and whenever What's New opens; omitted until then |

#### Terminal

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `cursor_style` | string | `"Block"` | Cursor shape: `"Block"`, `"Bar"`, or `"Underline"` |
| `cursor_blink` | bool | `false` | Enable cursor blinking |
| `scrollback_lines` | int | `10000` | Number of scrollback lines (100 - 20,000). The newest 1,000 stay in the terminal grid; older lines are kept compressed in memory, never on disk |
| `default_shell` | string | `"Default"` | Shell for new terminals. `"Default"` uses the system shell. On Linux/macOS you can also use `"Bash"`, `"Zsh"`, `"Fish"`, etc. |
| `show_shell_selector` | bool | `false` | Show shell picker in the terminal header |
| `show_start_page` | bool | `false` | New projects, tabs and splits open a Start Page instead of a shell. The page offers **Start Terminal** and the `start_page_buttons`; nothing runs until one is chosen. A remote daemon without Start Page support keeps starting terminals directly |
| `start_page_buttons` | array | `[]` | Start Page buttons in display order. Each has `name` and an optional `shortcut`. Shell commands use `command` and an optional `shell` (same format as `default_shell`; `null` uses the project's shell). Set `run_directly` to `true` to launch a program directly. |
| `auto_hide_single_terminal_header` | bool | `false` | Hide the 28px terminal header for standalone terminals. Its actions remain available from the owning project's focused-terminal menu. Multi-tab headers remain visible. |
| `show_active_terminal_title` | bool | `false` | Show the active terminal display name followed by ` – Okena` in the native window title (including Task View and time trackers), regardless of maximization. Custom terminal names take precedence. Each window uses its own terminal; no active terminal means `Okena`. |
| `show_terminal_name_when_inactive` | bool | `false` | Draw the terminal's name over every pane that does not have focus |
| `idle_timeout_secs` | int | `0` | Seconds before a terminal is considered idle (0 = disabled). Plain shells only: a terminal running an agent shows working, waiting or needs input from the agent's own signals, decided by the daemon. |
| `terminal_option_as_meta` | bool | `false` | macOS only: Option+key sends the Meta escape prefix (`ESC` + character) instead of composing a character (Option+B is `∫`). No effect on Linux/Windows, where Alt already encodes Meta. |

In **Settings → Start Page → Command Buttons**, a shell command runs after the
`terminal.on_create` hook and before the interactive shell handoff. On Windows,
end the command without a trailing comment when targeting WSL or a custom shell,
because the handoff is appended to the same line.

Enable **Run directly** to launch the executable and arguments from the same
**Command** field. Quote paths and arguments that contain spaces, for example
`"C:\Program Files\Codex\codex.exe" --no-daemon`. Direct commands use the same
Windows-style double quoting on all platforms, including remote projects.
Use double quotes to group words. Single quotes and backslashes before spaces
are literal. Use shell mode for pipes, redirection or variable expansion. The direct program
owns the pane and skips shell startup hooks. If the persistent
session must be recreated, Okena starts the saved program with the same
arguments. With a live session, Okena attaches to it. Direct launch with psmux
requires psmux 3.4 or newer. Standalone `;` and `\\;` arguments are reserved
by psmux.

```json
{
  "name": "Codex",
  "command": "codex.exe --no-daemon",
  "run_directly": true
}
```

Use a version of Okena with direct launch support when opening a profile that
contains direct command buttons or direct panes.

Record a shortcut while
adding or editing a button. The shortcut launches the configured command and shell
in the active Start Page pane or in a new tab beside the active running terminal.
It can also start the first terminal in a focused empty project when **Show Start Page
for new terminals** is on. With that setting off, the shortcut still works from a
running terminal.
Each shortcut uses a single [key combination](#keystroke-syntax), such as
`"shortcut": "ctrl-alt-shift-x"`. For a printable key, hold Shift with Ctrl or Alt,
or use a platform modifier outside Windows. Function keys are also available.
The recorder rejects shortcuts already assigned to another button or action,
including the first key of an existing multi-step shortcut, such as Ctrl+K.
Clear the shortcut to remove the assignment. Changing a shortcut requires a
connected local daemon that supports command tabs.
A shortcut edited into `settings.json` that is invalid or already taken stays
inactive: Okena logs a warning, the button's row in Settings shows the reason, and
Keyboard Shortcuts lists the button without a shortcut.
The shortcuts act in Okena windows, not in a detached terminal window, which has
no tabs to open a command in; there the key reaches the terminal program.

#### Session Backend

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `session_backend` | string | `"Auto"` | Session persistence backend. Values: `"Auto"`, `"None"`, `"Tmux"`, `"Screen"`, `"Dtach"`, `"Psmux"`. Auto prefers dtach, tmux, then screen on Unix, and psmux on Windows. |
| `auto_resume_agent_sessions` | bool | `false` | On restore, re-run the captured AI agent session's resume command (e.g. `claude --resume <id>`) as the pane's startup command. Applies when the pane comes back **without** its process, including a lost tmux/psmux session. With a live backend the existing process is attached and left alone. Codex uses `codex resume --no-daemon <id>`, OpenCode `opencode --session <id>`. See [Agent Status](agent-status.md#session-resume). |
| `expand_terminal_list_on_open` | bool | `false` | Reveal the project's **Terminals** list in the originating desktop window when a new terminal starts, or in the target window after an external terminal-focus request (for example `okena term focus` from an integration). In manual sidebar order it also expands the project's folder and worktree group. The request waits for the terminal to reach the desktop's layout. Restored sessions, switching panes in the desktop, notification clicks, and opening a Start Page before launching its terminal do not trigger it. |
| `pane_memory` | object | `{"enabled": true, "memory_high": "12G", "memory_max": "16G", "memory_swap_max": "4G"}` | Linux: each new terminal's program, service and hook terminals included, runs in its own systemd user scope (`okena-pane-<terminal id>-<nonce>.scope`) with these `MemoryHigh` / `MemoryMax` / `MemorySwapMax` limits and `OOMPolicy=continue` (systemd 253 and newer; with `--expand-environment=no` from 254, so `$` in a pane's command reaches it unchanged), so a runaway pane is throttled, then has its largest process OOM-killed, without touching other panes. Past `memory_high` the kernel pushes the pane into swap rather than killing it; `memory_swap_max` bounds how much, so one pane cannot fill the swap every pane shares, and idle sessions can still swap out. Sizes are strings in systemd's form: a byte count, `K`/`M`/`G`/`T` (powers of 1024) or `"infinity"`; `"0"` is valid only for `memory_swap_max` (no swap), and an invalid value resets the whole `pane_memory` object to its defaults. Under a session backend the scope holds the pane's program, not the dtach master or tmux/screen server; with no startup command the program is `$SHELL` (`$SHELL -l` under tmux), so tmux's `default-command` and screen's `shell` no longer apply. A dtach session that started outside a scope (before an update, or with `enabled: false`) is moved into one when a daemon reattaches it, except for processes already in a scope of their own; memory it already holds stays charged where it was. Scopes are off, with one warning in the log, when `systemd-run` or the user manager is unavailable (macOS, Windows, no `XDG_RUNTIME_DIR`), and when the daemon runs outside the user manager (e.g. started over SSH) without lingering, since logind stops every scope at logout (`loginctl enable-linger` keeps them). The check looks at the daemon only: under `session_backend: "Tmux"` with a tmux server that outlives the user's sessions, panes in it are stopped at logout unless lingering is on. Applies to panes created after a change. Check a pane with `systemctl --user status <pid>`. |
| `ai_proxy_enabled` | bool | `false` | Give new terminals `ANTHROPIC_BASE_URL` of the local AI proxy, which spreads `claude` requests over the accounts added in Settings → AI Proxy. See [AI proxy](ai-proxy.md). |

#### Sidebar

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `sidebar.is_open` | bool | `false` | Whether the sidebar starts open |
| `sidebar.auto_hide` | bool | `false` | Auto-hide the sidebar when focus leaves it |
| `sidebar.width` | float | `250` | Sidebar width in pixels (150 - 500) |
| `sidebar.remote_layout` | string | `"mixed"` | `"mixed"` keeps remote projects in the one list; `"separate"` shows a LOCAL section first and one REMOTE section per connected host, each with its own `+` to add a project there |
| `sidebar.host_stats` | string | `"off"` | CPU and memory of the local machine and each remote host in the sidebar: `"off"`, `"text"` (`CPU 41%  MEM 72%` in the status bar's colours) or `"gauge"` (labels with a small vertical gauge each). Shown on the LOCAL row and each host row in `separate`, on the REMOTE connection rows otherwise |
| `sidebar.worktree_marker` | string | `"project"` | The ring before a worktree row: `"project"` (the project colour) or `"status"` (its status column's colour). Shown in settings while the status board is enabled |
| `sidebar.worktree_guide` | bool | `false` | Thin guide in the parent's colour down an expanded family |
| `sidebar.worktree_attention` | bool | `false` | Bell on a worktree row while any of its terminals has an unseen bell or notification. The terminal you are looking at does not count |
| `sidebar.show_agents` | bool | `true` | Show the cross-project AGENTS section in the sidebar: agents running outside an agent session. Off hides it entirely; tab indicators and agent notifications still work |

#### Status Bar

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `status_bar.style` | string | `"detailed"` | `"detailed"` spells values out, `"minimal"` keeps only bars/graphs |
| `status_bar.show_metrics` | bool | `true` | Show the CPU and memory readout in the status bar |
| `status_bar.metrics_graph` | bool | `true` | Draw CPU and memory as short history graphs instead of single-value bars |

#### Status Board

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `status_board.enabled` | bool | `false` | Master switch for the status board (status pill in column headers, Status in the project menu, lanes, sidebar captions, the columns editor). Off, nothing of it renders. |
| `status_board.columns` | array | `[{"id":"todo","name":"To do"}, {"id":"in-progress","name":"In progress"}, {"id":"review","name":"Review"}, {"id":"done","name":"Done"}]` | Ordered columns a project or worktree can be sorted into (status pill, project menu → Status, lanes). `id` is the stable key stored on projects, `name` is what you see, optional `color` (`red`, `orange`, `yellow`, `lime`, `green`, `teal`, `cyan`, `blue`, `indigo`, `purple`, `pink`) tints the status pill, the lane spine and the sidebar caption. Rename freely; removing a column leaves its projects unassigned. See [status-board.md](status-board.md). |
| `status_board.no_status_color` | string | omitted (grey) | Colour of the *No status* group: its lane spine and sidebar caption. Same palette as a column `color`. Set it in Settings > General > Status Columns, on the *No status* row. |
| `status_board.no_status_position` | number | omitted (last) | Where the *No status* group stands in the board order: the number of columns before it (`0` = first). Past the end reads as last. Set it with the arrows on the *No status* row in Settings > General > Status Columns. |

#### File Opener

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `file_opener` | string | `""` | Editor command for opening file paths (e.g. `"code"`, `"cursor"`, `"zed"`, `"vim"`). Empty = system default |
| `close_file_viewer_on_open_externally` | bool | `false` | Close the file viewer (modal or detached window) after its "Open externally" button hands the file to the editor |

#### Diff Viewer

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `diff_view_mode` | string | `"Unified"` | Diff display mode: `"Unified"` or `"SideBySide"` |
| `diff_ignore_whitespace` | bool | `false` | Ignore whitespace changes in diffs |
| `diff_wrap_lines` | bool | `false` | Wrap long lines in Unified and Split diffs instead of scrolling horizontally |

#### Remote Server

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `remote_server_enabled` | bool | `false` | Enable the HTTP/WebSocket remote control server |
| `remote_listen_address` | string | `"127.0.0.1"` | Listen address for the remote server. Loopback is always bound too; if this address is missing at startup (e.g. Tailscale is down), the daemon starts without it, shows a warning, and retries it every 10 s |

#### Integrations

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `claude_code_integration` | bool | `false` | Show Claude Code status indicator in the status bar |
| `codex_integration` | bool | `false` | Show Codex status indicator in the status bar |
| `auto_update_enabled` | bool | `true` | Check for updates automatically |

#### GitHub

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `github_enterprise_hosts` | string[] | `[]` | GitHub Enterprise hosts to treat as GitHub (Settings → GitHub), e.g. `github.acme.corp`. Entries may be bare hosts or URLs. |
| `gh_path` | string | unset | The `gh` binary, or the directory holding it (Settings → GitHub). `~` is expanded. |

okena runs `gh` for tokens (`gh auth token`) and the worktree dialog's **From
PR** list. Started from the Dock or a desktop entry, okena doesn't inherit your
shell's `PATH`, so gh is looked for in order: `gh_path`, then `PATH`, then
`/opt/homebrew/bin`, `/usr/local/bin`, `~/.local/bin`,
`/home/linuxbrew/.linuxbrew/bin`, `/opt/local/bin`, `/snap/bin`, `/usr/bin`,
`~/.linuxbrew/bin` and `~/bin` (on Windows: `GitHub CLI` under Program Files
and Local AppData, and Scoop's shims). A `gh_path` that isn't an executable gh
is logged and skipped.

PR, CI and readiness status work for repos on any GitHub host: `github.com`, a
GHE.com tenant (`*.ghe.com`), a host gh is logged into (gh's `hosts.yml`),
`GH_HOST`, or a host in `github_enterprise_hosts`. Repos on other hosts are
skipped without a request. Endpoints and tokens follow gh:

| Host | API | Token env vars |
|------|-----|----------------|
| `github.com` | `https://api.github.com/` | `GH_TOKEN`, `GITHUB_TOKEN` |
| `<tenant>.ghe.com` | `https://api.<tenant>.ghe.com/` | `GH_TOKEN`, `GITHUB_TOKEN` |
| GHE Server | `https://<host>/api/v3/`, `/api/graphql` | `GH_ENTERPRISE_TOKEN`, `GITHUB_ENTERPRISE_TOKEN` |

Without an env var the token comes from `gh auth token --hostname <host>`. A
repo whose host has no token shows no PR or CI.

#### Claude Extension Settings

The Claude extension reads credentials from `~/.claude/.credentials.json` by default. If you maintain multiple Claude Code accounts (for example, a personal account and a work account in a different directory), you can override this via `extension_settings`:

```json
{
  "extension_settings": {
    "claude-code": {
      "config_dir": "/Users/you/.claude-work"
    }
  }
}
```

Precedence (highest to lowest):
1. `extension_settings."claude-code".config_dir` — explicit path in `settings.json` (tilde `~` is expanded)
2. `CLAUDE_CONFIG_DIR` environment variable — Claude CLI's own convention
3. `$HOME/.claude` — the default

If the configured directory does not exist, Okena logs a warning and falls back to the next tier.

#### Extensions installed from git

Extensions installed from a git repository (see [extensions.md](extensions.md))
use the same two settings as the built-in ones: their ids join
`enabled_extensions` when installed, and each one's configuration lives under
`extension_settings.<id>`, keyed by its manifest's `[[config]]` keys:

```json
{
  "enabled_extensions": ["claude-code", "cli-table"],
  "extension_settings": {
    "cli-table": { "jobs_file": "~/jobs.json", "stuck_after_minutes": 45 }
  }
}
```

Both are edited from Settings → Extensions and apply without a restart.
Removing an extension drops its entries. Its files and data live under
`<profile>/extensions/`.

#### Grok Extension

The daemon reads the Grok CLI session from `~/.grok/auth.json` on its own machine. `GROK_HOME` in the daemon's environment overrides that directory, matching the CLI. Enable the `grok` extension to show the usage meter. Okena only reads `auth.json` and never refreshes or writes the session. When the access token is expired or the usage API rejects it, the widget shows that the session expired. Okena never sends a request with a token that `auth.json` marks as expired; run `grok` to renew the session.

#### Hooks

Global lifecycle hooks run shell commands on project events. Each hook value is a shell command string (or `null` to disable).

```json
{
  "hooks": {
    "on_project_open": "echo 'Project opened'",
    "on_project_close": "echo 'Project closed'",
    "on_worktree_create": "npm install",
    "on_worktree_close": null,
    "pre_merge": "cargo test",
    "post_merge": "notify-send 'Merge complete'",
    "before_worktree_remove": null,
    "worktree_removed": null,
    "on_rebase_conflict": null,
    "on_dirty_worktree_close": null
  }
}
```

#### Worktree Defaults

Controls default behavior when creating and closing git worktrees:

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `worktree.path_template` | string | `"../{repo}-wt/{branch}"` | Path template for new worktrees. Variables: `{repo}` (repo folder name), `{branch}` (branch name) |
| `worktree.default_merge` | bool | `false` | Merge worktree branch on close |
| `worktree.default_stash` | bool | `false` | Stash changes on close |
| `worktree.default_fetch` | bool | `true` | Fetch from remote on close |
| `worktree.default_push` | bool | `false` | Push branch on close |
| `worktree.default_delete_branch` | bool | `false` | Delete branch after close |
| `worktree.auto_track` | bool | `false` | Opt-in. Add worktrees created outside Okena to the sidebar. See [worktrees](worktrees.md#worktrees-created-outside-okena) |
| `worktree.auto_track_ignore` | string[] | `[".claude/worktrees/agent-*"]` | Globs that discovery leaves alone, over the checkout path relative to the repository root |
| `worktree.show_hidden_when_focused` | bool | `false` | Clicking a project also shows its worktrees hidden with the eye toggle. Off: the zoom shows only the visible ones. See [worktrees](worktrees.md#sidebar-integration) |

The ports handed to worktrees by a [worktree setup](worktrees.md#worktree-setup):

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `worktree_ports.start` | integer | `41000` | First port of the range |
| `worktree_ports.end` | integer | `49999` | Last port of the range, included |

How [secret files](worktrees.md#secret-files) are fetched. The 1Password token
is not a setting:

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `secrets.python` | string | unset | A Python interpreter that can import the `onepassword` SDK, tried first when the `op` CLI is not on `PATH` |

#### Spaces

A **space** is a separate set of projects, agents, tasks and Library origins
inside one profile; [`spaces.md`](spaces.md) covers what one is and how it behaves. The
list lives here, and the keys below are the ones that belong to a space rather
than to the profile.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `spaces` | object[] | one Default space | The spaces, in selector order. Default is always present and always first; it cannot be renamed or deleted |
| `spaces[].id` | string | — | Stable id. Projects and folders point at it, so it does not follow a rename. `default` is reserved |
| `spaces[].name` | string | — | What the dot is called on hover and in the **+N** menu |
| `spaces[].connection` | string | — | The task backend connection this space reads, by connection id. Exactly one; unset falls back to `linear`, which is what every profile had before spaces |
| `spaces[].tasks` | object | `{}` | The hard filter scope on that connection: `{ "groups": { "<axis>": ["<group id>"] }, "labels": [...], "statuses": [...] }`, where an axis is `team`, `project`, `iteration` or whatever else the backend reports. Any of the values within one facet, all of the facets together. Empty means every task on the connection. Unknown keys are refused rather than read as "no filters" |
| `spaces[].library` | object | — | The space's Library origins and how they are found, per origin type ([Library](#library)) |
| `active_space` | string | `"default"` | Which space is showing. Belongs to the profile: switching it in any window or client switches it everywhere |

A `settings.json` with no `spaces` is migrated on load: one Default space is
built from `harness.task_provider`, `harness.specs`, `harness.knowledge` and the
legacy `harness.spec_repo`, and those four keys are dropped on the next save.
Connections themselves are not here — they hold credentials, so they live in
`<profile>/tasks_credentials.json`.

#### Library

The harness [Library](library.md) lists origins of three types. Each type has
its own block under `spaces[].library`, so each space has its own origins
([spaces.md](spaces.md)):

```jsonc
"library": {
  "knowledge": { "projects": true, "stores": ["acme-eng"], "order": ["store:acme-eng"] },
  "spec": { "registry": true, "projects": true, "folders": ["~/acme/specs"] },
  "freeform": { "folders": ["~/acme/notes"] }
}
```

Settings → Library edits all three. Registered stores are not in
`settings.json`: checkout paths are machine state, kept in okena's knowledge
registry (`<profile config dir>/knowledge/stores.yaml`) and in OpenSpec's own
registry.

**Knowledge origins** ([knowledge.md](knowledge.md)):

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `spaces[].library.knowledge.projects` | bool | `true` | Find knowledge in **that space's** projects: the stores a repository follows in `.okena/knowledge.yaml`, and its own `.okena/knowledge/` (or `root:`) folders. Worktrees and agent sessions are skipped |
| `spaces[].library.knowledge.stores` | string[] | — | The registered stores this space follows, by id. Unset is every registered store, which is what Default keeps; a newly added space starts with an empty list, so it follows none. An id naming a store that is no longer registered is skipped |
| `spaces[].library.knowledge.order` | string[] | `[]` | The order this space's knowledge origins layer in, as root keys (`store:<id>`, `path:<absolute path>`), top first. An origin not listed goes to the bottom; `okena-defaults` is always last and never listed; keys for origins that are gone drop out ([the order](knowledge.md#the-order)). Per space, so two spaces may follow the same store and layer it differently |
| `spaces[].library.knowledge.clone_dir` | string | `~/knowledge` | Folder a store is cloned into when no destination is given; the clone is named the way `git clone` names it |

There is no key naming one origin as the *source* of launch briefs. Templates,
partials and skills resolve across every knowledge origin okena can see, in the
order above ([resolution](knowledge.md#resolution)).

**Spec origins** ([specs.md](specs.md)):

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `spaces[].library.spec.registry` | bool | `true` | List every store in OpenSpec's registry. When off, a store is still shown if a project points at it. A newly added space starts with this off, so it begins with no spec origins |
| `spaces[].library.spec.projects` | bool | `true` | Find roots and `store:` pointers in **that space's** projects (worktrees and agent sessions are skipped) |
| `spaces[].library.spec.folders` | string[] | `[]` | Extra folders to show as spec origins without registering them. The order is the order they are shown in |
| `spaces[].library.spec.data_dir` | string | — | OpenSpec data directory. Unset resolves like the CLI: `$XDG_DATA_HOME/openspec`, else `~/.local/share/openspec` (`%LOCALAPPDATA%\openspec` on Windows) |
| `spaces[].library.spec.config_dir` | string | — | OpenSpec config directory holding `config.json`. Unset resolves `$XDG_CONFIG_HOME/openspec`, else `~/.config/openspec` (`%APPDATA%\openspec` on Windows) |
| `spaces[].library.spec.clone_dir` | string | `~/openspec` | Folder a store is cloned into when no destination is given; the clone is named the way `git clone` names it |

**Freeform origins** ([library.md](library.md#freeform-origins)):

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `spaces[].library.freeform.folders` | string[] | `[]` | The folders listed as freeform origins, in the order they are shown. Adding or removing one in the Library writes this list |
| `spaces[].library.freeform.clone_dir` | string | `~/library` | Folder a freeform origin is cloned into when no destination is given; the clone is named the way `git clone` names it |

Older shapes are read on load and written in this one on the next save:

| Older key | Read into |
|---|---|
| `spaces[].specs` | `spaces[].library.spec` |
| `spaces[].knowledge` | `spaces[].library.knowledge`, the saved order included |
| `harness.specs`, `harness.knowledge` | The Default space's `library.spec` and `library.knowledge` |
| `harness.spec_repo` | A folder in the Default space's `library.spec.folders` |
| `harness.knowledge.prompts` | Ignored and dropped |

#### Agent options

Permission options and extra arguments per agent okena knows, set in
Settings → Harness. They are added to every launch of that agent — task start,
coordinators, spec and knowledge drafts, doc refine, project scans and custom
sessions — and to its restarts, read from settings at the time. The agent is
matched by the command's file name (`/usr/local/bin/claude` is `claude`); any
other command gets none of them. Unset adds nothing to the command line.

Launch order: session id, these options, `extra_args`, the brief, okena's MCP
flags. The brief is always sent.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `harness.agents.claude.permission_mode` | string | — | `--permission-mode`: `manual`, `acceptEdits`, `auto`, `plan`, `dontAsk` or `bypassPermissions` |
| `harness.agents.claude.skip_permissions` | bool | `false` | `--dangerously-skip-permissions` |
| `harness.agents.claude.extra_args` | string[] | `[]` | Passed as given, one argument each |
| `harness.agents.copilot.mode` | string | — | `--mode`: `interactive`, `plan` or `autopilot` |
| `harness.agents.copilot.tool_permissions` | string | — | `allow_all_tools` (`--allow-all-tools`) or `allow_all` (`--allow-all`) |
| `harness.agents.copilot.extra_args` | string[] | `[]` | Passed as given |
| `harness.agents.codex.approvals` | string | — | `auto` (`--sandbox workspace-write --ask-for-approval on-request`) or `bypass` (`--dangerously-bypass-approvals-and-sandbox`) |
| `harness.agents.codex.extra_args` | string[] | `[]` | Passed as given |
| `harness.agents.opencode.auto_approve` | bool | `false` | `--auto`: approve every permission OpenCode's own config does not deny |
| `harness.agents.opencode.model` | string | — | Default model as `provider/model` (what `opencode models` lists), used when the brief's template and the launch pick none. Handed over in `OPENCODE_CONFIG_CONTENT`: OpenCode's TUI has no model flag |
| `harness.agents.opencode.extra_args` | string[] | `[]` | Passed as given |

Every OpenCode launch gets `--standalone`. Without it the TUI attaches to
OpenCode's shared background service, which reads neither the launch's
config variables nor the pane's `OKENA_TERMINAL_ID`. Its brief goes in
`--prompt` (the positional argument is a directory), its session is named at
launch with `--session ses_…`, and a restart resumes that session.

OpenCode takes its config only from the environment, so these launches carry
`@okena-env:NAME=VALUE` arguments: stored with the launch like any other
argument, removed from argv when the terminal spawns, and set on the process
instead. Okena uses `OPENCODE_CONFIG_CONTENT` (the model) and
`OPENCODE_CONFIG` (okena's MCP server and status plugin, see [Agent
Status](agent-status.md#opencode-integration)). Both are layered over the
user's own OpenCode config.

The old `harness.agent_args` is no longer read; a file that still has it loads,
and the key is dropped on the next save.

---

## keybindings.json

Custom keybindings override the defaults. The file maps action names to an array of binding entries. Each entry has a `keystroke`, an optional `context`, and an `enabled` flag.

Okena stores only custom action overrides in this file; omitted actions inherit the current defaults. A new file contains an empty `bindings` map until you customize a command. Complete arrays identical to defaults are omitted on explicit saves. Startup, dialog opening and reload only read the file; they never clean or reformat it. Each custom action keeps its full binding array; use `[]` to disable all defaults for that action. You can view and edit bindings in-app with `Cmd+K Cmd+S` / `Ctrl+K Ctrl+S`.

### Format

```json
{
  "version": 1,
  "bindings": {
    "ActionName": [
      {
        "keystroke": "cmd-d",
        "context": "TerminalPane",
        "enabled": true
      }
    ]
  }
}
```

### Keystroke Syntax

Keystrokes use modifiers joined by `-`:

- **Modifiers:** `cmd`, `ctrl`, `alt`, `shift`
- **Keys:** letters (`a`-`z`), numbers (`0`-`9`), symbols (`-`, `=`, `[`, `]`, `,`, etc.), and special keys (`escape`, `tab`, `enter`, `up`, `down`, `left`, `right`, `pageup`, `pagedown`)
- **Chords:** Two keystrokes separated by a space, e.g. `"cmd-k cmd-s"`

Examples: `"cmd-shift-d"`, `"ctrl-alt-left"`, `"shift-pageup"`, `"cmd-k cmd-t"`

### Platform Scoping and Search

Bindings can include `"platforms": ["macos"]` or `"platforms": ["windows", "linux"]`.
Omitting `platforms` applies a binding on every platform; an empty list applies it
nowhere. Complete legacy default arrays without platform metadata are recognized and
replaced with the current platform-scoped defaults. Partial or modified legacy arrays
remain custom and are preserved. Cmd/Super defaults apply to macOS and Linux; Ctrl defaults apply to every OS.
Bindings added in the dialog apply to the current OS. Platform restrictions affect dispatch as well as display.
macOS keeps the existing Ctrl alternatives alongside Cmd, and Linux keeps both Ctrl
and Super alternatives. Platform filtering must not remove previously supported
macOS/Linux assignments. Windows defaults never use the Win modifier. Directional focus and prompt-navigation
bindings that use Cmd/Super remain scoped to macOS/Linux; their commands remain
assignable on Windows. On Windows the recorder rejects any Win-key assignment. Existing custom JSON entries
containing Win are preserved for editing but stay inactive; the restriction applies
to every stroke of a chord and also covers the `cmd` and `super` aliases. Scope
macOS Cmd or Linux Super bindings to those platforms. Okena does not register OS-wide
hotkeys: a binding without `context` is global across Okena contexts only, while an
explicit context limits dispatch to that focused UI scope.
Older Okena versions do not understand these restrictions and can drop them on save.

The Keyboard Shortcuts dialog defaults to **All commands** and **Current OS only**.
Both dropdowns show their current selection and mark the selected option when open.
Unassigned commands have an Add button; disabled bindings remain visible as assigned.
Use **Record shortcut** to search by pressing one key combination or a two-step
chord. A chord prefix waits for the next key without a timeout. Escape clears the
capture; **Text search** exits capture mode. Captured shortcuts never execute actions.
OS-reserved shortcuts may be intercepted by the operating system before Okena sees them.

**Edit in keybindings.json** opens the active profile's file and closes the dialog.
If the file is missing, this explicit action creates it from the current custom
overrides; opening an existing file does not rewrite it. Reopen the dialog or use
**Reload from disk** to apply external changes. Loading and reloading are read-only.
Use **Clean keybindings…**, then confirm **Clean keybindings** in the modal dialog, to
remove redundant default entries and reformat the file explicitly. As with other
saves, unrecognized JSON fields are omitted. Clean does not create a missing file.
Cancel or closing the modal prompt leaves the file untouched. The same `gpui-component::AlertDialog` confirmation is used on Windows, macOS and
Linux, with a blocking overlay, keyboard actions and focus trapping. Custom shortcuts, disabled bindings and explicit empty arrays
are preserved; a concurrently edited file must be reloaded before cleaning. Invalid
configuration keeps the current bindings active and displays an error. Inline edits
refuse to overwrite a file changed externally while the dialog was open.

### Context Scoping

Bindings without a `context` are global. Adding a context limits the binding to when that UI element is focused:

- `"TerminalPane"` -- only when a terminal pane has focus
- `"SearchBar"` -- only when the search bar has focus
- `"Sidebar"` -- only when the sidebar has focus
- `"!TerminalPane"` -- everywhere except inside a terminal pane (how `FocusIslandSearch` shares `Cmd+F` with the terminal's `Search`)
- `"DiffViewer"` -- only when Git Diff has focus. Git Diff reserves its own navigation keys (Tab, arrows, `[`, `]`, Cmd/Ctrl+F, Cmd/Ctrl+C, Cmd/Ctrl+A); the shortcut recorder refuses them for bindings in this context and for global bindings of the Git Diff actions below

### Example: Custom Bindings

```json
{
  "version": 1,
  "bindings": {
    "SplitVertical": [
      { "keystroke": "cmd-d", "context": "TerminalPane" },
      { "keystroke": "ctrl-shift-d", "context": "TerminalPane" }
    ],
    "SplitHorizontal": [
      { "keystroke": "cmd-shift-d", "context": "TerminalPane" },
      { "keystroke": "ctrl-d", "context": "TerminalPane" }
    ],
    "Copy": [
      { "keystroke": "cmd-c", "context": "TerminalPane" },
      { "keystroke": "ctrl-shift-c", "context": "TerminalPane" }
    ],
    "ShowCommandPalette": [
      { "keystroke": "cmd-shift-p" },
      { "keystroke": "ctrl-shift-p" }
    ]
  }
}
```

### Disabling a Binding

Set `enabled` to `false` to disable a specific binding without removing it:

```json
{
  "bindings": {
    "ToggleSidebar": [
      { "keystroke": "cmd-b", "enabled": false },
      { "keystroke": "ctrl-b" }
    ]
  }
}
```

### Available Actions

| Action | Default Key (macOS / Linux) | Description |
|--------|----------------------------|-------------|
| `ToggleSidebar` | `Cmd+B` / `Ctrl+B` | Show or hide the sidebar |
| `ToggleSidebarAutoHide` | `Cmd+Shift+B` / `Ctrl+Shift+B` | Toggle sidebar auto-hide |
| `FocusSidebar` | `Cmd+1` / `Ctrl+1` | Focus the sidebar |
| `ClearFocus` | `Cmd+0` / `Ctrl+0` | Clear focus |
| `ShowCommandPalette` | `Cmd+Shift+P` / `Ctrl+Shift+P` | Open command palette |
| `ShowAgentLauncher` | `Cmd+Shift+O` / `Ctrl+Shift+O` | Start an agent: pick a project and machine. Enter starts a bare agent (no opening prompt), Cmd/Ctrl+Enter opens the New agent dialog filled in, Alt+Enter picks a task to start work on there. The sidebar's + on the Agents tab opens it too. |
| `ShowHome` | `Cmd+K Cmd+H` / `Ctrl+K Ctrl+H` | Open Home |
| `ShowAgentsOverview` | `Cmd+K Cmd+G` / `Ctrl+K Ctrl+G` | Open the Agents overview: every agent session side by side |
| `ShowProjectsOverview` | `Cmd+K Cmd+P` / `Ctrl+K Ctrl+P` | Open the Projects overview: a card per repository ([projects-overview.md](projects-overview.md)) |
| `ShowHarness` | `Cmd+K Cmd+A` / `Ctrl+K Ctrl+A` | Open Tasks |
| `ShowLibrary` | `Cmd+K Cmd+L` / `Ctrl+K Ctrl+L` | Open the Library |
| `NextView` | `Cmd+Alt+]` / `Ctrl+Alt+]` | Step to the next view in the sidebar's list (Home, Agents, Projects, Tasks, Library), wrapping. A focused project counts as the overview it was opened from. |
| `PreviousView` | `Cmd+Alt+[` / `Ctrl+Alt+[` | Step to the previous view in the sidebar's list |
| `NextAgent` | `Cmd+Alt+N` / `Ctrl+Alt+N` | Go to the next live agent session, in the Agents list's order, wrapping |
| `PreviousAgent` | `Cmd+Alt+P` / `Ctrl+Alt+P` | Go to the previous live agent session |
| `NextWaitingAgent` | `Cmd+Alt+A` / `Ctrl+Alt+A` | Go to the next agent session that is waiting on you; a toast says so when none is |
| `ToggleActiveAgents` | `Cmd+K Cmd+V` / `Ctrl+K Ctrl+V` | Switch the sidebar's Agents list between the Active view and the list grouped by project; opens a closed sidebar on the Active view ([agent-status.md](agent-status.md#the-active-view)) |
| `RestartAgentSession` | `Cmd+Alt+R` / `Ctrl+Alt+R` | Get the focused session's agent going again: reopen a closed session, resume a stopped agent, restart a running one. An agent okena cannot resume starts from its brief instead, unless it is running. |
| `StartAgentSessionFresh` | `Cmd+Alt+Shift+R` / `Ctrl+Alt+Shift+R` | Start the focused session's agent on a new conversation from its brief. Only for a stopped or closed session. |
| `StopAgentSession` | `Cmd+Alt+S` / `Ctrl+Alt+S` | Stop the focused session's agent. Its pane and worktrees stay. |
| `CloseAgentSession` | `Cmd+Alt+W` / `Ctrl+Alt+W` | Close the focused session, keeping its worktrees and branches |
| `DeleteAgentSession` | `Cmd+Alt+Backspace` / `Ctrl+Alt+Shift+W` | Open the focused session's delete card. Enter confirms, Escape cancels. |
| `OpenAgentStudio` | `Cmd+Alt+O` / `Ctrl+Alt+O` | Open the [studio](agent-studio.md) for the focused session |
| `ShowSettings` | `Cmd+,` / `Ctrl+,` | Open settings panel |
| `OpenSettingsFile` | `Cmd+Alt+,` / `Ctrl+Alt+,` | Open settings JSON file |
| `ShowKeybindings` | `Cmd+K Cmd+S` / `Ctrl+K Ctrl+S` | Show keybindings overlay |
| `ShowWhatsNew` | *(none)* | Open What's New with the release notes of recent versions |
| `ShowThemeSelector` | `Cmd+K Cmd+T` / `Ctrl+K Ctrl+T` | Open theme selector |
| `ShowSessionManager` | `Cmd+K Cmd+W` / `Ctrl+K Ctrl+W` | Open session manager |
| `ShowQuickSwitcher` | `Cmd+P` / `Ctrl+P` | Switch to an agent session or project in the active space. Lists the live sessions, then the projects, then the closed sessions; typing narrows them and Enter goes to the selected one. Every word of the query must appear in the row — its name, tickets, goal, last status, path or branch — as typed rather than fuzzily. |
| `ShowFileSearch` | unbound | File search. A query that matches an agent session in the active space (its name, tickets, goal, last status or projects) lists the session above the files; Enter goes to it. Every word of the query must appear in the session, as typed rather than fuzzily. |
| `ShowProjectSwitcher` | `Cmd+E` / `Ctrl+E` | Switch between projects |
| `SplitVertical` | `Cmd+D` / `Ctrl+Shift+D` | Split terminal vertically |
| `SplitHorizontal` | `Cmd+Shift+D` / `Ctrl+D` | Split terminal horizontally |
| `AddTab` | `Cmd+T` / `Ctrl+Shift+T` | Add a new tab |
| `CloseTerminal` | `Cmd+W` / `Ctrl+Shift+W` | Close the focused terminal |
| `ExportTerminalBuffer` | — | Export the focused terminal's scrollback to a file (tmux's own buffer under a tmux session backend, otherwise the terminal's full history) |
| `DetachTerminal` | — | Move the focused terminal into a separate window |
| `Copy` | `Cmd+C` / `Ctrl+Shift+C` | Copy selection |
| `Paste` | `Cmd+V` / `Ctrl+Shift+V` | Paste from clipboard |
| `Search` | `Cmd+F` / `Ctrl+F` (in terminal) | Search in terminal |
| `FocusIslandSearch` | `Cmd+F` / `Ctrl+F` (outside a terminal) | Put the cursor in the search island on Tasks and the Library, opening it if it is closed |
| `ToggleOverviewSearch` | `Cmd+Shift+S` / `Ctrl+Shift+S` | Open or close the search island on Tasks and the Library |
| `ScrollUp` / `ScrollDown` | `Shift+PgUp` / `Shift+PgDn` | Scroll terminal output |
| `ZoomIn` / `ZoomOut` | `Cmd+=` / `Cmd+-` | Zoom terminal font |
| `ResetZoom` | `Cmd+0` (in terminal) | Reset terminal zoom |
| `FocusNextTerminal` | `Cmd+Shift+]` / `Ctrl+Tab` | Focus next terminal |
| `FocusPrevTerminal` | `Cmd+Shift+[` / `Ctrl+Shift+Tab` | Focus previous terminal |
| `FocusLeft/Right/Up/Down` | `Cmd+Alt+Arrow` | Directional focus navigation |
| `ToggleFullscreen` | `Shift+Escape` (in terminal) | Toggle terminal fullscreen |
| `TogglePaneSwitcher` | `` Cmd+` `` / `` Ctrl+` `` | Quick pane switcher |
| `ToggleDiffLineWrap` | `Option+Z` / `Alt+Z` (in Git Diff) | Wrap long lines in Git Diff |
| `ToggleDiffIgnoreWhitespace` | `W` (in Git Diff) | Ignore whitespace changes in Git Diff |
| `ToggleDiffViewMode` | `S` (in Git Diff) | Switch Git Diff between Unified and Split |

Okena warns on startup if it detects conflicting keybindings (same keystroke and context assigned to different actions).

---

## Custom Themes

Place custom theme JSON files in the `themes/` sub-directory of your platform's config dir (e.g. `~/Library/Application Support/okena/themes/` on macOS). Okena creates this directory with an `example-theme.json` on first launch.

To activate a custom theme, set `theme_mode` to `"Custom"` in `settings.json`, then select your theme from the theme selector (`Cmd+K Cmd+T`).

### Theme File Format

```json
{
  "name": "My Theme",
  "description": "A brief description",
  "is_dark": true,
  "colors": {
    "bg_primary": "#1a1a1a",
    "bg_secondary": "#222222",
    "bg_header": "#282828",
    "text_primary": "#eeeeee",
    "text_secondary": "#999999",
    "text_muted": "#666666",
    "border": "#3a3a3a",
    "border_active": "#96cbfe",
    "border_focused": "#96cbfe",
    "cursor": "#ffa560",
    "term_foreground": "#bbbbbb",
    "term_background": "#000000",
    "term_red": "#ff6c60",
    "term_green": "#a8ff60",
    "term_yellow": "#ffffb6",
    "term_blue": "#96cbfe",
    "term_magenta": "#ff73fd",
    "term_cyan": "#c6c5fe",
    "term_white": "#eeeeee",
    "success": "#a8ff60",
    "warning": "#ffffb6",
    "error": "#ff6c60"
  }
}
```

All color fields are optional -- any field you omit falls back to the built-in dark theme default. Colors use standard hex format (`"#rrggbb"`).

### Color Categories

The full set of customizable colors includes:

- **Backgrounds:** `bg_primary`, `bg_secondary`, `bg_header`, `bg_selection`, `bg_hover`
- **Borders:** `border`, `border_active`, `border_focused`, `border_bell`, `border_idle`
- **Text:** `text_primary`, `text_secondary`, `text_muted`
- **Selection:** `selection_bg`, `selection_fg`
- **Search:** `search_match_bg`, `search_current_bg`
- **Terminal ANSI:** `term_black` through `term_white`, `term_bright_black` through `term_bright_white`, `term_foreground`, `term_background`, `term_background_unfocused`
- **UI elements:** `cursor`, `scrollbar`, `scrollbar_hover`
- **Status:** `success`, `warning`, `error`
- **Buttons:** `button_primary_bg`, `button_primary_fg`, `button_primary_hover`
- **Folders:** `folder_default`, `folder_red`, `folder_orange`, `folder_yellow`, `folder_lime`, `folder_green`, `folder_teal`, `folder_cyan`, `folder_blue`, `folder_indigo`, `folder_purple`, `folder_pink`
- **Diff:** `diff_added_bg`, `diff_removed_bg`, `diff_added_fg`, `diff_removed_fg`, `diff_hunk_header_bg`, `diff_hunk_header_fg`
- **Merge queue:** `merge_queue_emphasis`, `merge_queue_muted`

---

## Per-Project Settings

Individual projects can override global hooks and the default shell. These overrides are stored in `workspace.json` as part of each project's data (managed through the UI, not typically hand-edited).

### Per-Project Hooks

Each project has its own `hooks` object that overrides the global hooks from `settings.json`. Set a hook to a command string to override, or leave it `null` to fall back to the global setting.

### Per-Project Shell

Each project can specify a `default_shell` that overrides the global `default_shell` setting. When set to `null`, the project uses the global default.

---

## workspace.json

This file stores your project list, terminal layouts, and session state. It is **auto-managed** by Okena -- you should not need to edit it by hand.

Contents include:
- Project definitions (name, path, folder color)
- Terminal layout trees (splits, tabs, terminal IDs)
- Terminal custom names and hidden/minimized state
- Project ordering and folder groupings
- Worktree metadata for git worktree projects
- Active session name

Okena auto-saves this file (debounced at 500ms) whenever project or layout state changes. A backup is created before each save. If the file becomes corrupted, Okena attempts recovery and validation on load, normalizing layouts and fixing inconsistencies.

### Sessions

You can save and restore named workspace sessions via the session manager (`Cmd+K Cmd+W` / `Ctrl+K Ctrl+W`). Sessions are exported snapshots of `workspace.json` and stored alongside it.
