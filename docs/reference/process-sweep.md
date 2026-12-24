# Process sweep

Dev servers, Storybooks and watchers often outlive the terminal that started
them. A hook that starts them with `( cd dir; cmd ) & disown` leaves them
parented to launchd/init, outside every process tree Okena's terminal teardown
walks. Okena finds such processes by their working directory (cwd) in two
places:

- **Worktree removal** stops what still runs inside the checkout and is no
  longer attached to a terminal.
- **The orphan sweep** runs every few minutes in the daemon and stops
  orphaned processes whose cwd was deleted.

Both live in `okena_terminal::process_sweep` (the selection rules are pure
functions over a process snapshot) and log under the `[process-sweep]` prefix
in the daemon log. They work on macOS and Linux only: on Windows nothing is
stopped, and the periodic sweep does not run.

## What is never touched

- pid 1 and below, the daemon itself and its ancestors.
- Other users' processes: the snapshot only reads the current user's.
- Protected programs: the built-in names, plus the names in
  `process_sweep.protected_names`. Built in:
  - Okena and the agents it integrates with: `okena`, `claude`, `codex`;
  - Docker: `docker`, `dockerd`, `com.docker` (Docker Desktop's helpers);
  - terminal multiplexers and session holders: `tmux`, `tmate`, `screen`,
    `zellij`, `dtach`, `abduco`. Their server keeps the cwd it was first
    started in and hosts the sessions of every project;
  - editors and IDEs: `code` (VS Code and its helpers), `codium`, `vscodium`,
    `cursor`, `windsurf`, `zed`, `zeditor`, `sublime_text`, `subl`, `emacs`,
    `idea`, `webstorm`, `pycharm`, `goland`, `clion`, `rider`, `rustrover`,
    `phpstorm`, `rubymine`, `datagrip`, `fleet`;
  - browsers: `firefox`, `chrome`, `chromium`, `google-chrome`,
    `google chrome`, `brave`, `msedge`, `microsoft-edge`, `microsoft edge`,
    `vivaldi`, `opera`, `safari`.

  A process is protected when one of its identity tokens matches a name,
  ignoring case. The tokens are its process name, its executable's file name,
  an `.app` bundle on its executable path, and the file name of `argv[0]` and
  of `argv[1]` unless it is a flag (the script an interpreter runs, e.g.
  `node …/bin/codex`). A token matches a name when it equals it or starts with
  it followed by a character that is not a letter or digit: `okena` matches
  `okena`, `okena-daemon` and `Okena.app`, `docker` matches `Docker Desktop`
  and `docker-compose`, `code` matches `Code Helper (Plugin)`, a user's `vault`
  matches `vault` and `vault-agent`, but not `vaultwarden`. Paths elsewhere in
  `argv` do not count, so a dev server in `~/code/okena-wt/x` is not protected.
- The ancestors of an `okena`, `claude` or `codex` process, such as the shell
  that ran `okena worktree rm` from inside the checkout. Ancestors of other
  protected programs are not protected.
- Processes attached to a live terminal session: the process has a controlling
  terminal, or one of its ancestors does (a job `setsid`ed from a shell that is
  still open). That covers shells, editors and foreground jobs in Okena panes
  and in other terminal apps. Okena closes its own panes through terminal
  teardown; a job whose terminal session ended has no terminal any more (the
  kernel detaches it when the session leader exits), so it stays selectable.
  The daemon's own terminal, when it was started from one, does not count.
- Applications from an `.app` bundle (macOS) outside the checkout or
  development roots: editors, browsers, chat clients started from a shell in
  the checkout. A dev build inside the checkout (`node_modules/electron/…/
  Electron.app`) is not spared.

A process is only ever selected for its own working directory. Its children
and process group are not taken along: a host that happens to sit in a
checkout must not take what it runs for other projects with it, and a child
that runs elsewhere is left alone (it usually exits with its parent).

## Worktree removal

Every removal route (`okena worktree rm`, force-remove, Close Worktree with or
without merge) stops leftover processes inside `WorktreeRemovalPlan::remove` /
`remove_fast`: after the `before_worktree_remove` hook, the terminal teardown
and the close hooks, and before Git deletes or renames the checkout:

1. Select every process not sheltered above whose cwd is the checkout or
   inside it, compared by path component and under every spelling of the path
   (as given, canonical, and on macOS the `/var` ↔ `/private/var` twins).
2. Send `SIGTERM` (and `SIGCONT`, so a stopped process can act on it), wait up
   to 3 s, `SIGKILL` the survivors and wait up to 1 s more. Each pid is
   revalidated against its start time before every signal, so a reused pid is
   never hit. A process that has left the checkout since gets no `SIGKILL`.

Each stopped process is logged at info level with the worktree path. A failure
to inspect processes is a warning and never blocks the removal. The removal
first checks what Git would refuse (a locked worktree; without force also
uncommitted changes and submodules) and that the path still leads to the
checkout the removal was planned for, so a refused removal stops nothing.

## Orphan sweep

The daemon runs one pass every `process_sweep.interval_secs` seconds (default
300, clamped to 60–3600) while `process_sweep.enabled` (default on); both are
read every 30 s, `protected_names` at each pass. A process is stopped when all
of these hold:

- it is not sheltered (see above): not protected, not attached to a live
  terminal, not an application outside the roots;
- its cwd was deleted: the path no longer exists, or a different directory
  now sits there. A cwd that still exists never qualifies;
- that cwd lay under a development root;
- it is an orphan: its parent is init/launchd, the user's service manager
  (`systemd --user`, which Linux makes a child subreaper), the daemon itself
  (a reaper is recognized by its exact process or executable name, never by
  its arguments),
  or a process that qualifies itself (a dev server's worker under its orphaned
  launcher). A process whose parent is still alive (a shell, an editor, an
  app) belongs to that parent and is left alone;
- it is at least 60 s old (a process of unknown age is left alone).

Development roots are every tracked project directory, the directory holding
each worktree checkout (e.g. `…/app-wt/` for `…/app-wt/feature`), plus every
checkout removed during the daemon's life and its parent: the ones Okena
removed, and the ones the stale-checkout sweep found deleted. The parent of a
plain project (usually all of `~/code`) is not a root, also when a worktree
template puts checkouts next to the project. `/`, the home directory and its
ancestors are never roots, also when a root is a symlink to one of them.

Kills use the same `SIGTERM` → `SIGKILL` routine as removal. Every kill is
logged; a pass that stopped anything pushes one toast naming the programs.
`okena processes orphans --kill` runs as its own task in the daemon, so its
wait for the processes to exit does not hold up other commands.

On macOS the kernel keeps reporting a deleted cwd's last path (and its old link
count), so deletion is detected by looking the path up: gone, or a different
directory (`dev`/`ino`) now. On Linux `/proc/<pid>/cwd` carries a ` (deleted)`
suffix.

## From the command line

```bash
okena processes orphans            # dry run: pid, name, cwd, argv per candidate
okena processes orphans --kill     # stop them: pid, outcome, name, cwd, argv
okena processes orphans --json     # the daemon's reply
```

Both post `{"action":"sweep_processes","dry_run":…}` (`dry_run` defaults to
`true`). The reply is `{dry_run, dev_roots, candidates, killed}`; each
`killed` entry has an `outcome`: `terminated` (exited on `SIGTERM`), `killed`
(needed `SIGKILL`), `survived`, `gone` (exited before the first signal) or
`skipped` (no start time to revalidate the pid with).

## Settings

`process_sweep.enabled`, `process_sweep.interval_secs` and
`process_sweep.protected_names`, see
[configuration](configuration.md#process-sweep). Removal always stops leftover
processes, whatever `enabled` says; `protected_names` applies to both. Both
read the settings at the moment they run.
