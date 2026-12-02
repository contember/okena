# okena-daemon-core — GPUI-free daemon core

The authoritative half of the two-process architecture (ADR-0001). Runs the same
`okena-workspace` / `okena-services` code paths as the desktop, but driven by a
tokio reactor instead of GPUI's `Context`/`AsyncApp`.

## Critical invariants

- **NEVER add a `gpui` dependency to this crate or anything below it.** The gate
  is `cargo tree -p okena-daemon -e no-dev --prefix none -f '{p}' | grep '^gpui'`
  printing nothing. Enabling a gpui
  feature anywhere in the daemon graph breaks headless server/CI/container
  deployment, not just a build.
- **The daemon is the sole writer of `workspace.json`.** It takes
  `acquire_instance_lock()` as step 0 of `DaemonCore::new` — before binding a
  port or writing `remote.json` — and holds the `LockGuard` for its lifetime.
  Clients never write it.
- **Reactor tasks need the `LocalSet`.** Observers, `run_pty_loop`, service
  restarts, and the service arms of `daemon_command_loop` use `spawn_local`.
  They are spawned inside `LocalSet::block_on`; blocking subprocess work reaches
  the multi-thread pool via the held `Handle`. A `spawn_local` outside that scope
  panics at runtime.
- **Observer notifies can storm.** A services diff can bump `service_tick`,
  which re-runs the diff. Keep diffs idempotent (`sync_services`' `known` set,
  `sync_service_terminals`' equality check) and drop locks before re-entering —
  see the guards documented at the top of `observers.rs`.

## Architecture

The GUI reacts to GPUI entity `notify`; the daemon holds the same state behind
`Arc<parking_lot::Mutex<…>>` and turns each notify into a `watch` channel bump
that observer tasks await.

`DaemonReactor` (`reactor.rs`) owns three independent watch channels:

| Channel | Bumped by | Consumed by |
|---|---|---|
| `state_version` | anything persistent changing | autosave / snapshot observer |
| `workspace_tick` | `WorkspaceCx::notify` | workspace observers |
| `service_tick` | the service reactor's `notify` | service sync |

The two reactor trait families are what make the logic crates reactor-agnostic:

- `okena_workspace::context::WorkspaceCx` → impl in `workspace_cx.rs`
- `okena_services::manager`'s `ServiceCx` / `ServiceHandle` / `ServiceAsyncCx` →
  impl in `service_cx.rs`

## Files

| File | Purpose |
|------|---------|
| `daemon.rs` | `DaemonCore::{new,run}` — assembles managers, git watcher, bridge, `RemoteServer`; drives the reactor on a `LocalSet` until shutdown. |
| `claude_remote.rs` | Claude remote pane env: resolves the `okena` binary (on Linux handed to panes as `<profile dir>/bin/okena`, a hard link, else a copy stamped with the build's mtime, refreshed at every start, so a removed build does not break panes that outlive it), writes the embedded `preload.js` to the first private whitespace-free location (profile dir, `$XDG_RUNTIME_DIR`, the user cache dir, `$TMPDIR`) and re-ensures it every 10 min, composes the PTY env with the Claude account env. |
| `command_loop.rs` | `daemon_command_loop` — the gpui-free port of `remote_command_loop`. Handles `GetState` (builds `StateResponse`) and every action arm. Largest file in the crate. |
| `reactor.rs` | `DaemonReactor` shared state + `spawn_observers`. |
| `observers.rs` | The observer tasks: autosave, state snapshot, service sync. Re-entrancy guards live here. |
| `pty_loop.rs` | PTY event loop — drains `PtyEvent::Data`, hook-terminal exits, OSC hook-exit titles, activity bumps. |
| `git_poll.rs` | Background git-status poller: HEAD + index stat poll (250 ms visible, 2 s hidden) and the full-status loop (5 s cycles), plus the visible-only GitHub PR/CI fan-out. |
| `git_poll_schedule.rs` | Which projects get a full status walk per cycle: visible and active (change signal in the last 60 s) every cycle, visible and idle every 30 s, hidden only after a change signal (terminal output, index, HEAD; at most every 30 s) or every 5 min. Forced triggers bypass it. |
| `agent_activity.rs` | What each agent terminal is doing (`ApiProject::agent_activity`). Collects native hook events (command loop), bells/OSC notifications (PTY loop) and terminal input/output, resolves them with `okena_core::agent_activity::resolve`, clears a report's question once input answers it, and bumps `state_version` only on change. Clients never compute this. |
| `agent_usage.rs` | What each agent session has used (`ProjectData::agent_usage`): tokens read from the agent CLI's own records — Claude's transcript and its subagents', Codex's rollout, Copilot's event log — and Claude's cost, which only its status line reports (`ActionRequest::AgentUsageReport`, handled in the command loop). Reads only what was appended, on the blocking pool; writes the session and notifies only when a figure reads differently. Persisted with the session, so a stopped or closed one keeps it. Okena prices nothing itself. |
| `memory_poll.rs` | Resident memory of the daemon and of every terminal's process tree, per project (`ApiProcessMemory`). Published on a watch channel the stream attaches to each `SystemStatsChanged`. |
| `workspace_cx.rs` / `service_cx.rs` | Tokio impls of the reactor traits. |
| `daemon_config.rs` | Gpui-free settings/theme handlers. |
| `extensions.rs` | The extension host (`okena-extension-host`): starts it over the profile's `extensions/` folder, runs `Extension*` actions on the blocking pool, fills `StateResponse::extensions`, re-applies `enabled_extensions` / `extension_settings` after `SetSettings`, and checks for updates every six hours. |
| `soft_close.rs` | Soft-close deadline poll (grace window before killing a session). |
| `toast_poll.rs` | Drains `HookMonitor` toasts onto the stream. |
| `usage_poll.rs` | Claude Code / Codex / Grok usage poller (5 min, backoff, retry-after, 60 s refresh throttle). Reads extension toggles + Claude `config_dir` + working days from settings every 2 s; fetches via `okena-agent-usage` on the blocking pool (one fetch per provider at a time, even across config changes and past the 90 s watchdog); publishes into the server's `UsageHub` and acks refresh requests after publishing. Automatic fetches wait for a connected client (`UsageHub::clients`); the `claude` login is skipped while the hub holds a pool (`UsageHub::login_in_use`). |
| `ai_proxy.rs` | AI proxy glue: shell environment, proxy start, management commands, and the accounts poll (15 s, paused while no client is connected; it still checks that the proxy runs every 5 min and on every routed PTY spawn) that loads each account's history (≤ once a minute) and publishes the pool summary into `UsageHub::set_pool` and each account's windows with history into `UsageHub::set_pool_histories`, computed on the blocking pool. |
| `worktree_close_watchdog.rs` | Watches pending worktree closes. |
| `worktree_stale_sweep.rs` | Drops worktree projects whose checkout was deleted outside Okena and kills their terminals, as deleting the project does. |
| `worktree_discovery.rs` | Adds worktrees created outside Okena, minus `worktree.auto_track_ignore` and ones the user untracked (`dismissed_worktree_paths`). |

## Patterns

- **Mirror, don't fork.** When the GUI gains behaviour that belongs to DATA
  (per ADR-0001's split rule), port it here rather than leaving a client-side
  copy — a GUI-only path silently stops running once the client is thin.
- **`StateResponse` parity.** Fields the daemon legitimately does not own are
  per-window presentation (`focused_project_id`, `bounds`, `sidebar_open`,
  `folder_filter`) and are stubbed `None` on purpose. Everything else must be
  populated — a stub there is a real gap. See `docs/backlog/03-daemon-parity-follow-ups.md`.
- **Window ids on the wire** parse with `WindowId::from_wire` (`okena-state`),
  shared with the desktop client.

Related: `crates/okena-workspace/CLAUDE.md` (the logic being driven),
`crates/okena-remote-server/src/CLAUDE.md` (the protocol surface).
