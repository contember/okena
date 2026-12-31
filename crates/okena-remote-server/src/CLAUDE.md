# remote/ — Remote Control Server

HTTP/WebSocket API for controlling the application from external clients (CLI, mobile, web).

## Architecture

```
Client → HTTP/WS request
  → axum router (tokio runtime)
    → async_channel → daemon reactor (LocalSet)
      → execute command
      → oneshot reply → response
```

This server runs **only inside the daemon** (`okena-daemon-core`), never in the
desktop process — the GUI stopped self-hosting it when it became a thin client
(ADR-0001). The crate compiles gpui-free with `default-features = false`; the
`gpui` feature only forwards to `okena-workspace` for the GUI-side consumer.

Commands cross from the axum tokio runtime to the daemon's reactor via
`async_channel`, with results returned over `oneshot`. Client-side connection
logic lives in `crates/okena-remote-client/` (desktop) and `okena-transport`
(shared engine).

## Files

| File | Purpose |
|------|---------|
| `server.rs` | `RemoteServer` — starts tokio runtime, axum HTTP server. Port range 19100–19200 (auto-selects first available). Loopback/unspecified addresses must bind; another address that cannot (e.g. Tailscale down) is reported (a startup toast) and retried every 10 s on the same port. Writes `remote.json` discovery file. |
| `serve.rs` | Server bootstrap/run loop. |
| `local.rs` | Local-daemon toolkit: `discover()`, `running_daemon()`, `is_process_alive()`, `mint_local_token()`. |
| `tls.rs` | TLS setup + cert generation for standalone (non-loopback) deployments. |
| `auth.rs` | `AuthStore` — HMAC-SHA256 token auth, 6-digit pairing codes, rate limiting. `list_tokens` is the paired-device list, one entry per pairing: a refresh inherits the `pairing_id` and the device's latest label unless `X-Okena-Client` brings a new one, and `revoke_token` revokes every token of the pairing, which ends their streams. The list leaves out `local_desktop` records, which only the desktop's mint in `local.rs` and a loopback refresh of such a token create. |
| `bridge.rs` | `RemoteCommand` enum, `BridgeMessage` — channel factory connecting axum handlers to the daemon reactor. |
| `pty_broadcaster.rs` | tokio broadcast channel for PTY output fan-out to WebSocket clients. |
| `types.rs` | API request/response DTOs. |
| `claude_remote/` | `ClaudeRemoteHub`: open permission dialogs (hook long-polls), prompt delivery (MCP channel / PTY / queue until the turn ends), session state from hook events (a turn end recorded in the transcript ends an interrupted turn; a throttled probe that finds the shell running nothing marks a `claude` gone that died without `SessionEnd`), incremental JSONL transcript reader. Routes in `routes/claude.rs`; see `docs/reference/claude-remote.md`. |
| `usage.rs` | `UsageHub` — agent usage `watch` snapshot + refresh-request channel shared with the daemon's usage poller; merges the AI proxy pool (`set_pool`) into the Claude entry. |
| `routes/` | axum route handlers: health, pair, state, actions, stream, refresh, tokens, usage. |

## Key Patterns

- **Thread boundary**: All mutable state access happens on the daemon reactor's `LocalSet`. The tokio server only serializes/deserializes and forwards via channels.
- **Discovery file**: `remote.json` (in config dir) contains the port and auth info so clients can auto-discover the running instance.
- **Push cadence**: `state_changed` makes clients refetch the whole `/v1/state`, so bump
  `state_version` only for changes that live in the state. Git status has its own
  `git_status_changed` push and does not bump it. `system_stats_changed` goes out every 2 s
  unless the client sent `set_system_stats` with `enabled: false`.
- **PTY fan-out**: `PtyBroadcaster` uses tokio's `broadcast` channel so multiple WebSocket clients can subscribe to the same terminal's output independently.
- **Window model**: `GET /v1/state` returns `windows` (`ApiWindow[]`). The daemon serves a **single synthetic main window** (`command_loop.rs`, `GetState` arm) with `visible_project_ids` populated and the presentation fields (`focused_project_id`, `focused_terminal_id`, `fullscreen`, `bounds`, `folder_filter`, `sidebar_open`) left `None` — those are client-owned by design, not missing. Once a desktop declares its windows (`WsInbound::SetWindows`: id, kind, active, visible projects; kept per connection in `AppState::remote_windows`, dropped on close), `routes/state.rs` lists those instead, in connection order — so `okena ls` and `--window` see the desktop's real windows. The flat `focused_project_id`/`fullscreen_terminal` stay for backward compatibility.
- **Per-window action targeting**: `FocusTerminal`, `SetProjectShowInOverview`, `SetFullscreen`, `SetProjectLayout`, `SetStatusLanes` and `SetOverviewStatusLanes` accept an optional `window` field (`"main"` | extra UUID), parsed by `WindowId::from_wire` (`okena-state`). On the daemon, `None` and `"main"` target its synthetic main window; for an extra UUID it only validates `SetProjectShowInOverview` / `SetFullscreen` / `SetStatusLanes` (project, terminal) and leaves applying them to the desktop the server pushes them to. `POST /v1/actions` rejects an extra UUID no connected desktop declared via `SetWindows` (also `CreateWorktree`'s `window`) with "window not found", before the daemon runs the action.
- **Startup toasts** (`AppState::startup_toasts`, e.g. worktree projects dropped on load) are raised before any client connects. Web has no toast handler and mobile only logs them, so they go to the first connection that sends a non-empty `SetWindows` (a desktop), once per daemon start; if that write fails they stay held. Clients that never declare windows (web, mobile, TUI, CLI) never see them.
- **Desktop presentation is a one-shot push, never snapshot state.** Desktops own per-window focus, hidden sets, fullscreen, layout mode and status lanes; the daemon only owns its synthetic main window. After a REST `FocusTerminal`, `SetProjectShowInOverview`, `SetFullscreen`, `SetProjectLayout`, `SetStatusLanes` or `SetOverviewStatusLanes` succeeds, `routes/actions.rs` sends a `ClientPresentationRequest` (`okena-core/src/ws.rs`) on `presentation_tx`; every WS stream forwards it as `WsOutbound::TerminalFocusRequested` / `ProjectVisibilityRequested` / `FullscreenRequested` / `ProjectLayoutRequested` / `StatusLanesRequested` / `OverviewStatusLanesRequested`. A `CreateWorktree` with a `window` pushes `ProjectPlacementRequested` instead, built from the reply's `project_id` (the daemon assigns it; with `wait` that reply comes after the checkout, and a caller that disconnects earlier gets no placement); the desktop shows the project in that window only, and ignores a window it does not have. A failed action pushes nothing. Desktop clients prefix the ids and apply it to the requested window, else their active window (`okena-app/src/app/presentation_requests.rs`, `Okena::jump_to_terminal`); show/hide sets the requested state (idempotent), and a project not synced yet waits in `RemoteSyncState` until it materializes. Do not put these into state snapshots: replaying them on reconnect would steal focus and, for visibility, clobber the desktop's own hidden sets (see ed6137c9).

- **Update restart** (`POST /v1/update/restart`, management auth like `/v1/update/*`): `409` unless the status is `ReadyToRestart`. Spawns the replacement daemon (as `/v1/restart`), then pushes `WsOutbound::AppRestartRequested { version, daemon_pid }` on `app_restart_tx` to every desktop on this host — a connection in `local_connections` (Unix socket or loopback peer) that declared windows — and exits after the ack. The reply lists those desktops. The daemon restarts once here so two desktops cannot restart it twice; each desktop only waits for a daemon other than `daemon_pid` and relaunches itself (`okena-app/src/app/update_restart.rs`), and only for its local daemon connection.

- **Agent usage** (`GET /v1/usage`, `POST /v1/usage/refresh`, `GET /v1/usage/pool/{account_id}`, WS `usage_changed`): the daemon's `usage_poll` (okena-daemon-core) fetches Claude Code / Codex / Grok usage and publishes full `ApiUsage` snapshots into `UsageHub`; the daemon's `ai_proxy` accounts poll adds the account pool with `UsageHub::set_pool` and each account's windows with history with `UsageHub::set_pool_histories` (served by the pool route, never pushed), and every published change gets a `generated_at` no older than the snapshot it replaces. Routes read the latest snapshot; refresh enqueues a request with a oneshot ack (the poller throttles to 60 s per provider and respects a 429 `retry-after`; an error backoff only spaces the automatic poll) and returns the snapshot the poller published when it applied the request (sent back on the ack, so a fetch that lands before the caller wakes still reads `fetching: true`; 2 s cap, then the current snapshot), so `fetching` answers "did a fetch start". Every WS stream registers a `UsageClient` (both polls pause their cadence while none is registered), sends the snapshot right after `auth_ok`, then on each change (`send_if_modified` ignores `generated_at`-only changes). Wire types and their docs: `okena-core/src/usage.rs`; user-facing reference: `docs/reference/remote.md`.

## Clients

The `okena <subcommand>` CLI (`crates/okena-cli/`, see its CLAUDE.md) is the primary agent-facing client and talks this same API. Mobile/web clients use `crates/okena-remote-client/`.
