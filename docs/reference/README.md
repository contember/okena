# reference

How the system works **now** — architecture, conventions, runbooks. Flat files,
`kebab-case.md`.

Rules (see [`../CLAUDE.md`](../CLAUDE.md)): describe the current state only — no
status updates, no TODOs (file those in `../backlog/`), no design rationale (that's
a `../decisions/` ADR). Update reference in the **same change** that alters
behaviour.

<!-- index the reference docs here, one line each -->

- [`glossary.md`](glossary.md) — domain terms: workspace, project, worktree, folder, layout, window.
- [`configuration.md`](configuration.md) — settings file, keybindings, per-project config.
- [`hooks.md`](hooks.md) — lifecycle hooks: events, config shape, execution.
- [`agent-status.md`](agent-status.md) — agent lifecycle, conversation identities, Claude Code hooks and resume.
- [`ai-proxy.md`](ai-proxy.md) — Claude account pool proxy: setup, routing, lifecycle, files.
- [`status-board.md`](status-board.md) — manual per-project / per-worktree statuses: status pill, sidebar groups, status lanes in the main area, the columns setting, the `okena status` CLI.
- [`services.md`](services.md) — Docker Compose integration and port detection.
- [`worktrees.md`](worktrees.md) — git worktree projects: create, close, parent linkage.
- [`process-sweep.md`](process-sweep.md) — stopping leftover processes: on worktree removal and the daemon's orphan sweep, `okena processes orphans`.
- [`remote.md`](remote.md) — remote control server: pairing, HTTP/WS API, TLS.
- [`claude-remote.md`](claude-remote.md) — chat view of `claude` panes for web and mobile: prompts, dialogs, transcript.
- [`mobile.md`](mobile.md) — React Native mobile client architecture (uniffi over `okena-mobile-ffi`).
- [`testing.md`](testing.md) — repo-wide test-selection rules, GPUI harness setup and the Windows terminal-title test helper.

For crate-level and module-level detail, read the `CLAUDE.md` next to the code
(`crates/*/CLAUDE.md`, `crates/okena-app/src/**/CLAUDE.md`, `web/`, `mobile/rn/`).
