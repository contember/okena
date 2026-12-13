# Okena

Cross-platform terminal multiplexer built with Rust and GPUI (from Zed editor).

## Git Rules

- **Never revert or discard changes you didn't make.** If you see unexpected modifications in the working tree (e.g. from worktrees, other branches, or manual edits), leave them alone. Only stage and commit your own work.

## Build Commands

```bash
cargo build
cargo run
cargo test --workspace
```

On a machine that leases CPU cores to agents, run `cargo test` under a 2-vCPU
lease; a build may take 4. `cargo test` averages about one busy core, so a
wider lease only holds vCPUs other sessions are waiting for.

On Windows, build from **x64 Native Tools Command Prompt for VS 2022** to avoid link.exe PATH conflicts with Git for Windows.

**Don't share one `CARGO_TARGET_DIR` between git worktrees.** Cargo keys a
workspace crate by its path relative to the workspace root and decides
freshness by file mtimes, so two worktrees with the same layout share build
units. A build in worktree A that finishes after you edited worktree B marks
B's crates fresh, and B's next `cargo build` reuses A's code without
recompiling: `Finished` in seconds, a binary from the wrong branch. Give every
worktree its own `target/` (the default). If you must share one to save a
rebuild, `touch` the files you changed before building, and check that cargo
prints `Compiling` for those crates.

Dev and test builds carry line tables only (`[profile.dev] debug =
"line-tables-only"`): backtraces keep function names and `file:line`, a
debugger cannot show variables. For a debugger session build with
`CARGO_PROFILE_DEV_DEBUG=full cargo build`; it rebuilds every workspace crate,
and so does the next build without it.

## Project Structure

```
src/                        # Thin `okena` binary entry point (main.rs, assets.rs, smoke_tests.rs)
crates/                     # All logic — 46 crates, see below
docs/                       # Project docs (see "Docs" at the bottom)
mobile/                     # Mobile app — React Native UI (mobile/rn) over the Rust core via uniffi (crates/okena-mobile-ffi)
web/                        # Web client (React + TypeScript + xterm.js)
assets/                     # Fonts, icons (assets/icons/*.svg referenced as icons/*.svg)
examples/                   # Extension library (cli-table, git-tree) and an extension template
scripts/                    # Build & utility scripts
```

### Architecture in one paragraph

Okena runs as **two processes**: a GPUI-free daemon that owns all authoritative
state (projects, layouts, PTYs, git, services, hooks, persistence) and thin
clients that own only presentation. The desktop spawns its own local daemon over
loopback; web, mobile and remote clients speak the same protocol. Local and
remote projects render through identical machinery. See
[ADR-0001](docs/decisions/0001-headless-two-process-daemon.md). The one exception
is the optional AI account proxy (`okena --ai-proxy`), which outlives the daemon
so persisted `claude` sessions keep working
([ADR-0004](docs/decisions/0004-ai-proxy-process.md)).

### Crate layout

Everything lives in `crates/`; `src/` is only the binary entry point.

| Crate | Purpose |
|-------|---------|
| `okena-state` | Pure data types: `WorkspaceData`, `ProjectData`, `FolderData`, `WindowState`, `HooksConfig`, `Toast`. No GPUI. Each project and folder records the **space** it is in. |
| `okena-layout` | `LayoutNode` recursive tree + algorithms (split/normalize/merge_visual_state) |
| `okena-hooks` | Lifecycle hook execution (`HookRunner`, `HookMonitor`). Decoupled from `okena-workspace`. |
| `okena-workspace` | `Workspace` entity, persistence, settings, sessions, action methods, spaces (`spaces.rs`). Reactor-agnostic via `WorkspaceCx` (gpui optional). |
| `okena-terminal` | PTY management, shell config, session backends |
| `okena-git` | Git status, diff parsing, worktree operations |
| `okena-theme` | Theming system (built-in + custom themes) |
| `okena-ui` | Design tokens, shared UI utilities |
| `okena-files` | File search, file viewer, syntax highlighting |
| `okena-highlight` | syntect/tree-sitter syntax highlighting shared by the file viewer, diff viewer and markdown code blocks |
| `okena-syntax` | tree-sitter declaration facts (name, kind, visibility, span, attributes) for Rust and TypeScript. Sibling of `okena-highlight`: that one colours source, this one describes its shape. |
| `okena-review` | What a comparison is made of: path-based file roles, and the test split that moves `#[cfg(test)]` volume out of implementation — both inline scopes and whole files gated by a `mod` declaration elsewhere |
| `okena-markdown` | Markdown parsing and rendering |
| `okena-views-terminal` | Terminal pane, layout container, split/tabs views |
| `okena-views-sidebar` | Sidebar, space selector, project list, folder list, drag-and-drop |
| `okena-views-git` | Diff viewer, worktree dialog, git status UI |
| `okena-views-remote` | Remote connection dialogs |
| `okena-views-services` | Service panel views |
| `okena-remote-client` | Remote client connection manager |
| `okena-services` | Docker Compose, port detection |
| `okena-openspec` | OpenSpec on disk, CLI-compatible: store registry (with the CLI's lock), store identity, root discovery, planning tree, store setup. What a Library `spec` origin is read and written with (`docs/reference/specs.md`). GPUI-free. |
| `okena-knowledge` | Knowledge stores on disk (ADR-0003): store identity, project `.okena/knowledge.yaml`, okena's per-profile store registry, discovery, the entry tree (docs/skills/agents/templates), clone/fetch/fast-forward sync and store setup over `okena-git`, launch prompts and built-in skills, and project maps (`project-map.yaml`, ADR-0005) read and validated. What a Library `knowledge` origin is read and written with. GPUI-free. |
| `okena-automations` | What an automation is and when it runs: job config (`settings.automations`), cron, GitHub workflow-run matching, the Linear label intake's rules and ledger, the state the daemon keeps between ticks. Pure; the daemon's `automations` loop does the I/O. See `docs/reference/automations.md`. |
| `okena-extensions` | Built-in (in-process, GPUI) extension system: usage, status, updater |
| `okena-extension-api` | Rust SDK for extensions installed from git; holds the `okena:extension` WIT (`wit/extension.wit`) |
| `okena-extension-host` | Runs extensions from git as WASM (wasmtime) for the daemon: manifest, permissions, dependency check, install/update/remove. GPUI-free. See `docs/reference/extensions.md`. |
| `okena-views-extensions` | Native views for extensions from git: their own view, table/tree/chart components, Settings → Extensions install and config |
| `okena-ext-usage` | Usage extension: Claude, Codex and Copilot limits on the status bar, which agents chosen in its settings |
| `okena-ext-status` | Status extension: Claude, Codex, GitHub and GitLab status pages on the status bar, which services chosen in its settings |
| `okena-ext-grok` | Grok usage extension |
| `okena-ext-updater` | Self-update system |
| `okena-core` | Shared data types only (no networking): wire schema (`api`), WS message types (`ws`), profiles, spaces (`spaces`, `connections`), the harness Library's origins and typed keys (`library`, `freeform`; `docs/reference/library.md`), theme colors, process bus, key handling, canvas geometry (`canvas`) and the agent studio's graph and layout (`agent_studio`; `docs/reference/agent-studio.md`). Depended on by every crate. |
| `okena-transport` | Networking/transport over the `okena-core` schema: async client engine (WS connection + TLS pinning, `client` feature) and blocking HTTP + `remote_action` (`blocking-http` feature). Holds the heavy optional deps (tokio/reqwest/tungstenite/rustls) split out of `okena-core`. |
| `okena-mobile-ffi` | uniffi FFI surface for the React Native mobile app (`mobile/rn`); self-contained ConnectionManager / TerminalHolder engine over `okena-core` |
| `okena-app` | Desktop UI/app layer: GPUI views, app coordinator, keybindings, action dispatch. The `okena` binary is a thin shell over this. |
| `okena-app-core` | Headless app-logic layer: global observable settings + action-execution glue over the workspace. No views. |
| `okena-daemon-core` | GPUI-free daemon core: tokio reactor impls, observer reactor, PTY loop, git poller, command loop, `DaemonCore`. |
| `okena-daemon` | Standalone GPUI-free daemon binary. Gate: `cargo tree -p okena-daemon -e no-dev --prefix none -f '{p}' \| grep '^gpui'` must print nothing. |
| `okena-ai` | GPUI-free Claude account pool proxy, run as `okena --ai-proxy`; outlives the daemon. |
| `okena-remote-server` | The HTTP/WS server itself: routes, auth/pairing, PTY broadcaster, daemon bridge, local-daemon discovery. |
| `okena-cli` | `okena <subcommand>` — controls a running instance over the remote HTTP API. Gated before GUI startup in `main.rs`. |
| `okena-tui` | Proof-of-concept terminal UI client for a running daemon. |
| `okena-agent-harnesses` | Built-in `AgentHarness` implementations (resume argv per agent id reported over `OSC 9001`) and their registry install. GPUI-free so the daemon links the same ones. See `docs/reference/agent-status.md`. |
| `okena-agent-usage` | GPUI-free agent usage core: Claude/Codex/Grok credentials (file, macOS Keychain, `~/.codex/auth.json` + token refresh, the Grok CLI session), usage fetch + parsing into `ApiUsage`, retry/backoff, history, pace/working-days math, and the AI proxy pool model + summary. Driven by the daemon's `usage_poll` and `ai_proxy`. |
| `okena-usage` | GPUI usage-bar UI behind the Claude/Codex/Grok widgets, plus `GlobalDaemonUsage` (the desktop mirror of the daemon's usage snapshot). Re-exports the pure math from `okena-agent-usage`. |

## Module-Specific Context

Read these when working in the corresponding areas:

- `crates/okena-app/src/CLAUDE.md` — Desktop app architecture, event flow, GPUI entity model
- `crates/okena-app/src/app/CLAUDE.md` — Main app entity, daemon connection, detached windows
- `crates/okena-app/src/keybindings/CLAUDE.md` — Keyboard actions, bindings config
- `crates/okena-daemon-core/CLAUDE.md` — The daemon: reactor traits, LocalSet, gpui-free invariants
- `crates/okena-ai/CLAUDE.md` — AI account proxy: process lifetime, credentials, routing
- `crates/okena-remote-server/src/CLAUDE.md` — Remote control server (HTTP/WS API)
- `crates/okena-cli/src/CLAUDE.md` — CLI subcommands over the remote API
- `crates/okena-workspace/CLAUDE.md` — State management, `WorkspaceCx`, LayoutNode tree, persistence
- `crates/okena-terminal/CLAUDE.md` — PTY threading model, shell detection
- `crates/okena-git/CLAUDE.md` — Diff parsing, worktree operations
- `mobile/rn/CLAUDE.md` — React Native mobile app (uniffi over `okena-mobile-ffi`)
- `web/CLAUDE.md` — React web client
- `docs/reference/testing.md` — Test-selection rules + GPUI test harness setup

<!-- AGENT-DOCS:POINTER (managed by the agent-docs skill — edit the body freely,
     keep the markers) -->
## Docs

Project docs live in [`docs/`](./docs/) and follow a fixed structure — start at
[`docs/CLAUDE.md`](./docs/CLAUDE.md) (the operating manual) and
[`docs/INDEX.md`](./docs/INDEX.md) (the map). In short:

- `docs/reference/` — how the system works now.
  ([`spaces.md`](docs/reference/spaces.md) first if you are wondering why a
  sidebar shows one set of projects and not another.)
- `docs/decisions/` — ADRs (the *why*), immutable.
- `docs/backlog/` — decided work not yet scheduled · `docs/sprints/` — active
  work-plans · `docs/archive/` — shipped.
- `docs/ideas/` — proposals, no commitment.

Path is the status (no `status:` fields); when you finish or supersede something,
move/delete it per `docs/CLAUDE.md`. This file and the per-crate `CLAUDE.md`s
outrank `docs/reference/` where they overlap.
<!-- /AGENT-DOCS:POINTER -->
