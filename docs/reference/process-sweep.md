# Process sweep

Dev servers, Storybooks and watchers often outlive the terminal that started
them. A hook that starts them with `( cd dir; cmd ) & disown` leaves them
parented to launchd/init, outside every process tree Okena's terminal teardown
walks. Okena finds such processes by their working directory (cwd) in two
places:

- **Worktree removal** stops everything still running inside the checkout.
- **The orphan sweep** runs every few minutes in the daemon and stops
  processes whose cwd was deleted.

Both live in `okena_terminal::process_sweep` (the selection rules are pure
functions over a process snapshot) and log under the `[process-sweep]` prefix
in the daemon log.

## What is never touched

- pid 1 and below, the daemon itself and its ancestors.
- Other users' processes: the snapshot only reads the current user's.
- Protected programs: the built-in names `okena`, `claude`, `codex`,
  `docker`, `dockerd` and `com.docker` (Docker Desktop's helpers), plus the
  names in `process_sweep.protected_names`. A process is protected when one
  of its identity tokens matches a name, ignoring case. The tokens are its
  process name, its executable's file name, an `.app` bundle on its
  executable path, and the file name of `argv[0]` and of `argv[1]` unless it
  is a flag (the script an interpreter runs, e.g. `node …/bin/codex`). A
  token matches a name when it equals it or starts with it followed by a
  character that is not a letter or digit: `okena` matches `okena`,
  `okena-daemon` and `Okena.app`, `docker` matches `Docker Desktop` and
  `docker-compose`, a user's `vault` matches `vault` and `vault-agent`, but
  not `vaultwarden`. Paths elsewhere in `argv` do not count, so a dev server in
  `~/code/okena-wt/x` is not protected.
- The ancestors of an `okena`, `claude` or `codex` process, such as the shell
  that ran `okena worktree rm` from inside the checkout. Ancestors of other
  protected programs are not protected.
- Anything reached only through a protected process: descendants and process
  groups are not walked through one.

## Worktree removal

Every removal route (`okena worktree rm`, force-remove, Close Worktree with or
without merge) stops leftover processes inside `WorktreeRemovalPlan::remove` /
`remove_fast`: after the `before_worktree_remove` hook, the terminal teardown
and the close hooks, and before Git deletes or renames the checkout:

1. Select every unprotected process whose cwd is the checkout or inside it,
   compared by path component and under every spelling of the path (as given,
   canonical, and the macOS `/var` ↔ `/private/var` twins).
2. Add their descendants, and for a selected process-group leader (other than
   the daemon's own group) every member of its group, then drop protected ones
   (built-in names and `process_sweep.protected_names`).
3. Send `SIGTERM` (and `SIGCONT`, so a stopped process can act on it), wait up
   to 3 s, `SIGKILL` the survivors and wait up to 1 s more. Each pid is
   revalidated against its start time before every signal, so a reused pid is
   never hit.

Each stopped process is logged at info level with the worktree path. A failure
to inspect processes is a warning and never blocks the removal. A standard
(non-force) removal checks the dirty refusal first, so a removal Git would
refuse stops nothing.

## Orphan sweep

The daemon runs one pass every `process_sweep.interval_secs` seconds (default
300, clamped to 60–3600) while `process_sweep.enabled` (default on); both are
read every 30 s, `protected_names` at each pass. A process is stopped when all of these hold:

- it is not protected;
- its cwd was deleted: the path no longer exists, or a different directory
  now sits there. A cwd that still exists never qualifies;
- that cwd lay under a development root;
- it is at least 60 s old (a process of unknown age is left alone).

Development roots are the parent directory of every tracked project and every
worktree checkout (e.g. `…/app-wt/` for `…/app-wt/feature`), plus every
checkout removed during the daemon's life and its parent: the ones Okena
removed, and the ones the stale-checkout sweep found deleted. `/`, the home
directory and its ancestors are never roots.

The orphan goes with its descendants and its process group (same rules and
`SIGTERM` → `SIGKILL` routine as removal). Every kill is logged; a pass that
stopped anything pushes one toast naming the programs.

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
