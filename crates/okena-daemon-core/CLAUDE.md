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
| `git_poll.rs` | Background git-status poller: HEAD + index stat poll (250 ms visible, 2 s hidden) and the full-status loop (5 s cycles), plus the visible-only GitHub PR/CI fan-out. Each repository's open-PR list (one GraphQL request per 25 PRs, every ~60 s, every ~15 s while a shown or linked checkout's checks are pending) also answers for its checkouts: a project whose branch has an open PR there, opened from its `origin`, reads `pr_info` / `ci_checks` off the list and sends no request of its own; the per-project requests remain for a branch with no open PR, a repository without a list and a list older than ~150 s. Every listed PR's checks are kept in `PrChecksCache` for the command loop's `GitPrChecks` arm (`git_poll::pr_checks`: from the cache, else one request off the loop). |
| `git_poll_schedule.rs` | Which projects get a full status walk per cycle: visible and active (change signal in the last 60 s) every cycle, visible and idle every 30 s, hidden only after a change signal (terminal output, index, HEAD; at most every 30 s) or every 5 min. Forced triggers bypass it. |
| `agent_activity.rs` | What each agent terminal is doing (`ApiProject::agent_activity`). Collects native hook events (command loop), bells/OSC notifications (PTY loop) and terminal input/output, resolves them with `okena_core::agent_activity::resolve`, clears a report's question once input answers it, and bumps `state_version` only on change. In an agent session the session's report applies to its agent pane only; another pane is a *pane agent* when its launch/title, its foreground process (probed every 2 s on the blocking pool, `probe_pane_foregrounds`) or its agent status says so, and is read by its own report in `AgentSessionState::panes`, which goes with the pane (`docs/reference/agent-status.md#agent-groups`). Clients never compute this. |
| `agent_usage.rs` | What each agent session has used (`ProjectData::agent_usage`): tokens read from the agent CLI's own records — Claude's transcript and its subagents', Codex's rollout, Copilot's event log — and Claude's cost, which only its status line reports (`ActionRequest::AgentUsageReport`, handled in the command loop). Reads only what was appended, on the blocking pool; writes the session and notifies only when a figure reads differently. Persisted with the session, so a stopped or closed one keeps it. Okena prices nothing itself. |
| `memory_poll.rs` | Resident memory of the daemon and of every terminal's process tree, per project (`ApiProcessMemory`). Published on a watch channel the stream attaches to each `SystemStatsChanged`. |
| `workspace_cx.rs` / `service_cx.rs` | Tokio impls of the reactor traits. |
| `daemon_config.rs` | Gpui-free settings/theme handlers. |
| `extensions.rs` | The extension host (`okena-extension-host`): starts it over the profile's `extensions/` folder, runs `Extension*` actions on the blocking pool, fills `StateResponse::extensions`, re-applies `enabled_extensions` / `extension_settings` after `SetSettings`, and checks for updates every six hours. |
| `soft_close.rs` | Soft-close deadline poll (grace window before killing a session). |
| `toast_poll.rs` | Drains `HookMonitor` toasts onto the stream. Startup toasts (worktree projects dropped on load) go to `RemoteServer::start` instead, which holds them for the first desktop client. |
| `usage_poll.rs` | Claude Code / Codex / Grok usage poller (5 min, backoff, retry-after, 60 s refresh throttle). Reads extension toggles + Claude `config_dir` + working days from settings every 2 s; fetches via `okena-agent-usage` on the blocking pool (one fetch per provider at a time, even across config changes and past the 90 s watchdog); publishes into the server's `UsageHub` and acks refresh requests after publishing. Automatic fetches wait for a connected client (`UsageHub::clients`); the `claude` login is skipped while the hub holds a pool (`UsageHub::login_in_use`). |
| `ai_proxy.rs` | AI proxy glue: shell environment, proxy start, management commands, and the accounts poll (15 s, paused while no client is connected; it still checks that the proxy runs every 5 min and on every routed PTY spawn) that loads each account's history (≤ once a minute) and publishes the pool summary into `UsageHub::set_pool` and each account's windows with history into `UsageHub::set_pool_histories`, computed on the blocking pool. |
| `worktree_close_watchdog.rs` | Watches pending worktree closes. |
| `worktree_stale_sweep.rs` | Drops worktree projects whose checkout was deleted outside Okena and kills their terminals, as deleting the project does. |
| `automations/` | The automations loop (`docs/reference/automations.md`): wakes each minute, fires scheduled and GitHub-triggered jobs, runs the Linear label intake and PR auto-approve, posts to Slack. Starts and tells agents through the self bridge (`agent_start_session`, `task_start_work`, `agent_send_instruction`); gh, Linear and Slack calls go to the blocking pool. Answers `Automations*` actions over a channel (`automations::ask`). State in `<profile>/automations_state.json`. |
| `automations/loops.rs` | The loop supervisor's I/O (`docs/reference/automations.md#loops`): each minute, per running loop, finds the session's PR, reads it with one `gh api graphql` call (not from `git_poll`, which only polls what a client shows), runs `okena_automations::loops::decide`, and carries out its actions. Nudges are rendered `loop-*` flows sent with `agent_send_instruction`. It arms and disarms auto-merge, asks and reminds reviewers, and escalates through a toast and Slack. It mirrors `AgentLoop` onto the session (`AgentSessionState::looped`) and notifies clients only when that changed. Answers `LoopSet` / `LoopStatus`, and `PrReviewCandidates` / `PrRequestReview` for the `review required` chip (picker and choice pure in `okena_automations::review_request`). |
| `automations/project_run.rs` | Project runs (`docs/reference/automations.md#project-runs`): answers `ProjectRunStart` / `ProjectRunControl` through `automations::ask`, and `ProjectRunStatus` from a snapshot (`publish` / `snapshot`) taken on every save, so a status read never waits on a busy minute. Each minute, and after any control, per active run: reads the project (`group_detail`, `group_blockers`, the Verify ticket's children) on the blocking pool, runs `okena_automations::project_run::{merge_tickets, follow, follow_qa, plan}`, and carries out the plan through the self bridge (`task_start_work` + `Engine::set_loop` + `agent_set_started_by` under the run's lead; QA's `project-verify` brief and `test_env_start`; a fix ticket through `create_task`). Outcomes go to the ticket with the intake's labels. Runs live in `automations_state.json` (`runs`). |
| `automations/orchestrator.rs` | The orchestrator (`docs/reference/automations.md#orchestrator`): answers `OrchestratorTool` by resolving the caller's terminal to its session and checking it with `okena_automations::orchestrator::permit` against `automations.orchestrator.mode` before acting (other sessions: read tools only). Acts through the self bridge (`agent_send_instruction`, `agent_stop`/`agent_close`, `create_worktree` with `wait`, `agent_start_session`); a loop is set with `Engine::set_loop` directly, since `LoopSet` over the bridge would wait on this same loop. `OrchestratorOpen` starts the session (`SessionBrief::Orchestrator`, `AgentPurpose::Orchestrator`) or reuses the open one, remembered in `automations_state.json`. `deliver_wakes` runs each minute and sends due wakes to idle sessions through the `orchestrator-wake` partial. |
| `handover.rs` | Moving an agent session to another machine (`docs/reference/handover.md`), both ends: snapshot the checkout to a hidden ref and upload the Claude conversation over the remote API (`agent_handover`); take the upload, fetch the snapshot and settle the branch (`agent_handover_upload`/`_receive`), then the workspace step through the self bridge (`agent_handover_attach`). Set up by `init` in `daemon.rs`. |
| `machines/` | Machines joined over SSH (`docs/reference/remote.md` § Machines over SSH). `join.rs` runs a `MachineJoin` as a job (probe → install → run → reach → pair, each on the blocking pool with a timeout) that `MachineJoinStatus` reads; `probe.rs`, `install.rs`, `run.rs` hold the scripts sent to the box and the pure decisions over their output (reuse or build, missing packages, the port); `ssh.rs` runs a script with the system `ssh` in batch mode; `tunnel.rs` keeps an `ssh -N -L` per machine with backoff, reconciled against the saved connections every 30 s. The commit to build is `OKENA_SOURCE_COMMIT`, embedded by `build.rs`. `setup.rs` answers `MachineSetupStatus`, the setup checklist of this machine (`docs/reference/devbox.md` § Setup checklist): `status` is pure over `Facts` (settings, project count, task connections, which secrets are set, whether projects name secret files and what can fetch them), `Env` (home, the cmd-twr directory) and a `Runner` (finds and runs `gh` and `git`, each with a timeout), so tests run on a fixture home; `handle` gathers the real ones and runs them on the blocking pool. `setup_apply.rs` answers `MachineSetupApply` and `MachineSetupExport` (`docs/reference/devbox.md` § Setup file; types in `okena_core::setup_file`): `plan` is pure over a `BoxState` (projects with their `origin`, settings, task connection kinds, home, default clone folder) and an `Identity` (`gh` login, git's global name and email), apart from looking at the folders it would clone to; `apply` runs the `todo` steps in order through the `Machine` trait and plans again after each, which is what makes a second apply a no-op; `export` writes a file from a `BoxState`. The daemon's `Machine` acts only by sending the daemon its own actions over the self bridge (`CloneProject` and a wait for the row to stop creating, `AddProject`, `SetWorktreeSetup`, `SetSettings`, `TaskConnectionAdd`), on the blocking pool, one apply at a time. A settings step is validated with `preview_settings_patch`, as `SetSettings` would. `run(file, dry_run)` is the entry point for a caller that builds a `SetupFile` in Rust. |
| `machines/import_cmd_twr.rs` | Answers `MachineImport` (`docs/reference/devbox.md` § Import from cmd-twr) in three pure parts: `read` (a cmd-twr directory and its worktrees into a `Source`; roots from `OKENA_CMD_TWR_DIR`, `OKENA_CMD_TWR_WORKTREES_DIR`, `OKENA_CMD_TWR_URL`), `convert` (setup files for `setup_apply::run`, plus what one cannot say) and `import` over the `Okena` and `SourceApi` traits, so tests run on a fixture with fakes. Credentials are `Secret`s (no `Debug` of the value) and every step's text goes through a `Redactor`. The daemon's `Okena` acts through the self bridge (`AddProject`, `SetWorktreeSetup`, `AgentAdoptSession`, `TasksConnectApiKey`) and `automations::integrations::set_secret`; `HttpApi` calls cmd-twr's local API. The marker `<profile>/import_cmd_twr.json` makes a re-run a no-op and settles the `cmd_twr` checklist row. |
| `worktree_setup.rs` | Worktree setup (`docs/reference/worktrees.md#worktree-setup`): merges the repository's `okena.yaml` `worktree_setup` with the project's, applies files on the blocking pool (`apply_files_blocking`) and ports under the workspace lock (`finish`) between the checkout and `on_worktree_create` in the `CreateWorktree` task, toasts failed items, and answers `GetWorktreeSetup` / `SetWorktreeSetup`. `WorktreeSetupSyncSecrets` (`sync_secrets`, off the loop) writes only the effective setup's secret files into the owning project's main checkout; `SetWorktreeSetup` runs the same once afterwards when a token is set (`sync_secrets_after_set`). Ports reach terminals, services and hooks through `okena_terminal::checkout_env`, which the workspace observer keeps in step (`CheckoutEnvSync`). |
| `test_env.rs` | Test environments (`docs/reference/test-environments.md`): answers `TestEnvStart` / `TestEnvStop` / `TestEnvReport` / `TestEnvStatus` / `TestEnvDetect` / `TestEnvPropose` / `TestEnvSave` (the arms and the `test_env_*` helpers above its tests in `command_loop.rs`). Resolves a session's checkout (its tasks' worktrees, else its own directory) and its repository (`repo_of`: main checkout, key `github.com/owner/name` from `origin`), picks the spec with `okena_core::test_env::choose` (okena.yaml > the detected one in `<profile>/test-envs/<slug>.yaml` > a guess), assigns ports through `Workspace::assign_worktree_ports` (`test-env:<component>`, exported as `OKENA_TEST_ENV_PORT_*`) and hands the services to `ServiceManager::start_test_env_services`. Nothing to plan → okena's own detection session (`execute::test_env_detect::open_detect_session`, `AgentPurpose::TestEnvDetect`; one per repository, open until it proposes `done`), with the start kept in `WAITING` until then; the session's own agent is never messaged. `propose` validates every mode (`test_env::validate`) before keeping a proposal. `TestEnvStatus` runs on the blocking pool and probes every address of each running environment (`probe` of `test_env::probe_target`: its `health`, else its port; `annotate_health` keeps since when each has not answered in `DOWN_SINCE` and puts `liveness` on each environment, from `test_env::liveness`) and checks each checkout's `requires:` (`annotate_requirements` behind the `Checker` trait, `ShellChecker` = the login shell with an 8 s timeout, results kept a minute) after the locks are let go. Previews go through `gh` behind the `Gh` trait (`SystemGh` = `automations::gh::run`), on the blocking pool. Records are stored on the session (`AgentSessionState::test_envs`); `DaemonCore::new` runs `settle_after_restart` so okena's own running ones read stopped after a restart. Ports come from `test_env::test_env_ports` (47000-49999 by default, clear of per-worktree ports); `TestEnvStop { remove }` also deletes the record (`remove`). |
| `secret_files.rs` | The 1Password provider behind `okena_workspace::worktree_setup::SecretFileProvider` (`docs/reference/worktrees.md#secret-files`). The service-account token is the secret `onepassword_token` (`automations/integrations.rs`); `detect` picks `op` on `PATH`, else the first of `secrets.python`, `/app/.venv/bin/python`, `python3` that imports the SDK within 2 s and runs the embedded `secret_file_read.py`. Children run through `okena_core::process` with a 15 s timeout and get the token in their environment only. `write_secret` is the atomic 0600 write that leaves an unchanged file alone. Blocking: callers are on the blocking pool. Never log a child's stdout or the token; a failure's reason is the child's last stderr line with the token cut out. |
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
