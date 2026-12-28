# Lifecycle Hooks

Okena can run shell commands automatically in response to project and worktree events. Hooks let you automate tasks like installing dependencies, running linters, notifying services, or launching AI agents to resolve conflicts.

## Configuration

Hooks are configured in two places:

- **Global** -- `settings.json` in your platform's config dir (macOS: `~/Library/Application Support/okena/`, Linux: `~/.config/okena/`) under the `"hooks"` key. Applies to all projects.
- **Per-project** -- stored in `workspace.json` on each project entry. Overrides the global default when set.

Per-project hooks take priority. If a project does not define a given hook, the global value is used. If neither is set, the hook does not fire.

### Global hooks (settings.json)

```json
{
  "hooks": {
    "on_project_open": "echo opened",
    "on_worktree_create": "npm install",
    "pre_merge": "./scripts/lint.sh"
  }
}
```

### Per-project hooks

Per-project hooks are set through the project settings UI and persisted in `workspace.json`. They follow the same key names as the global hooks.

## Available Hooks

| Hook | Timing | Sync/Async | Description |
|------|--------|------------|-------------|
| `on_project_open` | After a project is opened | Async | Run setup tasks when a project loads. |
| `on_project_close` | When a project is removed | Async (headless) | Cleanup when a project is deleted. No PTY terminal is created since the project is being removed. |
| `on_worktree_create` | After a worktree is created | Async | Install deps, configure environment for a new worktree. |
| `on_worktree_close` | After a worktree is removed | Async (headless) | Cleanup after worktree deletion. Runs headlessly. |
| `pre_merge` | Before a merge operation | **Sync** | Runs before merge and blocks until complete. If the hook exits non-zero, the merge is aborted. |
| `post_merge` | After a successful merge | Async | Run post-merge tasks (notifications, CI triggers). |
| `before_worktree_remove` | Before a worktree is deleted | **Sync** | Runs before removal on every route (Close Worktree, `okena worktree rm`, force-remove). Non-zero exit aborts the removal. See [below](#before_worktree_remove). |
| `worktree_removed` | After a worktree is deleted | Async | Post-removal cleanup (e.g., delete remote branch). |
| `on_rebase_conflict` | When a rebase encounters conflicts | Async | React to rebase conflicts. Supports `terminal:` prefix. |
| `on_dirty_worktree_close` | When closing a worktree with uncommitted changes | Async | Handle dirty worktree state. Supports `terminal:` prefix. |

**Sync hooks** block the operation until the command completes. If they exit non-zero, the operation is aborted and an error is shown.

**Async hooks** run in the background and do not block the UI. Failures produce a toast notification.

**Headless hooks** run without a visible terminal (via `sh -c` on Unix, `cmd /C` on Windows). These are used for hooks that fire during teardown when creating a PTY terminal is not practical. On Unix they get the same `PATH` as hook terminals (the inherited one plus the usual user tool directories: Homebrew, `/usr/local/bin`, `~/.cargo/bin`, `~/.local/bin`, …) unless the hook's environment sets `PATH` itself, so a hook that works in a terminal also works headless when Okena was started from the Dock or a desktop entry.

### before_worktree_remove

Typically stops what the worktree runs outside Okena (`docker compose down`,
a dev stack). It runs with the project's directory as cwd and the base
variables plus `OKENA_BRANCH` and `OKENA_MAIN_REPO_PATH`, before Okena tears
down the worktree's terminals and services:

- **Close Worktree** (dialog, sidebar): in a hook terminal you can watch. The
  removal continues when it exits 0; any other exit cancels the close and
  shows a toast.
- **`okena worktree rm`**: headless (`sh -c`, with the same extended `PATH`
  as a hook terminal), right after the uncommitted-changes check and before
  the check that no Compose container still uses the checkout. A non-zero
  exit or the 5-minute timeout fails the removal with
  `before_worktree_remove hook failed: Hook failed (exit N): <last lines of
  stderr, or of stdout when stderr is empty>` (a timeout reads `Failed to
  execute hook '<command>': process timed out: <the same lines>`); the
  checkout, its terminals and its project row stay.
- **Force-remove** of a checkout Git no longer tracks: headless the same way,
  and a failure keeps everything as well. A hook that runs Git always fails in
  such a checkout, and force-remove is the only way to remove the row, so the
  close dialog then offers **Delete Anyway**: the hook runs again and the
  folder is deleted even when it fails. The hook is skipped when the checkout no longer
  exists; when only a monorepo project's subdirectory is gone, it runs from the
  checkout root, which it also gets as the project path.

## Hook Terminals

By default, hook commands run as background PTY terminals visible in the service panel. For hooks that support multi-line commands (`on_rebase_conflict`, `on_dirty_worktree_close`), you can use the `terminal:` prefix to spawn a command in a new interactive terminal pane:

```
terminal: claude -p "Fix the rebase conflicts in this repo"
```

Multi-line hook commands are split by newline. Each line is an independent action:

```
echo "logging something"
terminal: claude -p "resolve conflicts"
terminal: htop
```

- Lines without a prefix run as background commands.
- Lines with `terminal:` open a new visible terminal pane with the command.

Empty lines and leading/trailing whitespace are ignored.

## Environment Variables

Hooks receive context through environment variables. The working directory is set to the project path.

### Base variables (all hooks)

| Variable | Description |
|----------|-------------|
| `OKENA_PROJECT_ID` | Unique ID of the project |
| `OKENA_PROJECT_NAME` | Display name of the project |
| `OKENA_PROJECT_PATH` | Filesystem path to the project |
| `OKENA_FOLDER_ID` | ID of the folder containing the project (if any) |
| `OKENA_FOLDER_NAME` | Display name of the folder (if any) |

### Worktree and branch variables

Available on worktree and merge hooks.

| Variable | Description |
|----------|-------------|
| `OKENA_BRANCH` | Current branch name |
| `OKENA_TARGET_BRANCH` | Target branch for merge operations (`pre_merge`, `post_merge`, `on_rebase_conflict`) |
| `OKENA_MAIN_REPO_PATH` | Path to the main repository (merge and worktree-remove hooks) |

### Terminal variables

| Variable | Description |
|----------|-------------|
| `OKENA_TERMINAL_ID` | Unique ID of the terminal. Also exported into every pane — see "Pane environment" below. |
| `OKENA_TERMINAL_NAME` | Custom name of the terminal, if set (`terminal.on_close` only) |
| `OKENA_EXIT_CODE` | Exit code of the terminal process (`terminal.on_close` only) |

### Pane environment

Three variables are exported into **every** terminal session Okena spawns, not
just into hook commands. They are a stable contract for third-party tooling —
the [agent status](agent-status.md) integration is built on them.

| Variable | Description |
|----------|-------------|
| `OKENA_TERMINAL_ID` | The pane's terminal id. Echo it back as the `tid=` parameter of an in-band sequence so Okena can drop a status that lands in the wrong pane. |
| `OKENA_TTY_FILE` | Path of a file naming the pane's **current** slave pty (Unix only). Okena rewrites its contents on every spawn and reattach, so it stays correct for a pane that outlives an Okena restart. Prefer it. |
| `OKENA_TTY` | The pane's slave pty path as of launch (Unix only). Same device, but frozen — a pane that survives a restart keeps pointing at a pty that now belongs to someone else. Use it only as a fallback. |

Write in-band sequences to the pane's slave pty: it reaches Okena's reader even
from a process with no controlling terminal, and even through a nested
tmux/dtach pty. All three are routed through the pane's launch environment, so
they reach the shell inside a tmux/screen/dtach session as well as a plain one.

### Conflict variables

| Variable | Description |
|----------|-------------|
| `OKENA_REBASE_ERROR` | Error message from a failed rebase (`on_rebase_conflict` only) |

### Variable availability by hook

| Hook | `PROJECT_*` | `FOLDER_*` | `BRANCH` | `TARGET_BRANCH` | `MAIN_REPO_PATH` | `REBASE_ERROR` | `TERMINAL_ID` | `TERMINAL_NAME` | `EXIT_CODE` |
|------|-------------|------------|----------|-----------------|-------------------|----------------|---------------|-----------------|-------------|
| `on_project_open` | yes | if in folder | | | | | | | |
| `on_project_close` | yes | if in folder | | | | | | | |
| `on_worktree_create` | yes | if in folder | yes | | | | | | |
| `on_worktree_close` | yes | if in folder | yes | | | | | | |
| `pre_merge` | yes | if in folder | yes | yes | yes | | | | |
| `post_merge` | yes | if in folder | yes | yes | yes | | | | |
| `before_worktree_remove` | yes | if in folder | yes | | yes | | | | |
| `worktree_removed` | yes | if in folder | yes | | yes | | | | |
| `on_rebase_conflict` | yes | if in folder | yes | yes | yes | yes | | | |
| `on_dirty_worktree_close` | yes | if in folder | yes | | | | | | |
| `terminal.on_create` | yes | if in folder | worktree | | | | | | |
| `terminal.shell_wrapper` | yes | if in folder | worktree | | | | | | |
| `terminal.on_close` | yes | if in folder | worktree | | | | yes | if set | yes |

For `terminal.on_create` and `terminal.shell_wrapper`, environment variables are exported into the shell session so they persist after the hook command runs. For worktree projects, `OKENA_BRANCH` is included automatically.

## Hook Monitor

Okena tracks the last 50 hook executions in the hook monitor. Each execution records:

- Hook type and command
- Project name
- Start time and duration
- Status: Running, Succeeded, Failed (with exit code and stderr), or SpawnError
- Associated terminal ID (when using PTY execution)

When a hook fails or cannot start, Okena shows a toast notification with the first line of stderr (truncated to 120 characters).

## Examples

### Auto-install dependencies on worktree creation

```json
{
  "hooks": {
    "on_worktree_create": "npm install"
  }
}
```

### Run linting before merge

```json
{
  "hooks": {
    "pre_merge": "./scripts/lint.sh"
  }
}
```

Since `pre_merge` is synchronous, the merge will be aborted if linting fails.

### Launch Claude to resolve rebase conflicts

```json
{
  "hooks": {
    "on_rebase_conflict": "terminal: claude -p \"There are rebase conflicts. Please resolve them.\""
  }
}
```

This opens an interactive terminal pane running Claude with a prompt to fix the conflicts.

### Cleanup after worktree removal

```json
{
  "hooks": {
    "worktree_removed": "git push origin --delete $OKENA_BRANCH"
  }
}
```

### Handle dirty worktree close with stash and notification

```json
{
  "hooks": {
    "on_dirty_worktree_close": "git stash push -m \"auto-stash on close: $OKENA_BRANCH\"\nterminal: echo 'Changes stashed for branch $OKENA_BRANCH'"
  }
}
```

The first line stashes changes in the background. The second line opens a terminal showing the confirmation.
