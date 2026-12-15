# reference

How the system works **now** — architecture, conventions, runbooks. Flat files,
`kebab-case.md`.

Rules (see [`../CLAUDE.md`](../CLAUDE.md)): describe the current state only — no
status updates, no TODOs (file those in `../backlog/`), no design rationale (that's
a `../decisions/` ADR). Update reference in the **same change** that alters
behaviour.

<!-- index the reference docs here, one line each -->

- [`glossary.md`](glossary.md) — domain terms: space, workspace, project, worktree, folder, layout, window.
- [`spaces.md`](spaces.md) — spaces: the selector, what a switch changes, per-space task connections and filters, per-space Library origins, and what every client shows.
- [`configuration.md`](configuration.md) — settings file, keybindings, per-project config.
- [`hooks.md`](hooks.md) — lifecycle hooks: events, config shape, execution.
- [`agent-status.md`](agent-status.md) — agent lifecycle, the sidebar's Agents views (grouped and Active) and card emphasis, conversation identities, Claude Code hooks and resume.
- [`devbox.md`](devbox.md) — starting on a devbox: the daemon, a client, the work environment, the `setup-okena` skill that does it through an interview, and the setup file a team shares so the next person answers less.
- [`handover.md`](handover.md) — moving a running agent session to another machine (a devbox): branch, uncommitted changes and conversation go along.
- [`projects-overview.md`](projects-overview.md) — the Projects overview: a card per repository, across machines, with what needs attention, its agents and open pull requests.
- [`home.md`](home.md) — the Home page: agents at work per machine, what needs you, background work, schedules, your pull requests.
- [`automations.md`](automations.md) — agents started by a schedule, a GitHub workflow run or a Linear label; PR auto-approve; Slack posts.
- [`ai-proxy.md`](ai-proxy.md) — Claude account pool proxy: setup, routing, lifecycle, files.
- [`status-board.md`](status-board.md) — manual per-project / per-worktree statuses: status pill, sidebar groups, status lanes in the main area, the columns setting, the `okena status` CLI.
- [`services.md`](services.md) — Docker Compose integration and port detection.
- [`agent-studio.md`](agent-studio.md) — the agent studio: one session on a canvas with its sub-agents, task, spec change and wireframes, PRs, CI, tests, test environments, resources and what needs you; how to open it, the lanes, each card's click, where the data comes from.
- [`test-environments.md`](test-environments.md) — a dev server or preview deployment of an agent's checkout: `test_env:` in okena.yaml, modes, ports, the panel section, the MCP tools; [`examples/test-env-okena.yaml`](examples/test-env-okena.yaml).
- [`wireframes.md`](wireframes.md) — wireframes as a session resource: review loop, Create wireframe and detection, the devbox relay, OpenPencil, project-run gating, sharing to Linear.
- [`worktrees.md`](worktrees.md) — git worktree projects: create, close, parent linkage.
- [`extensions.md`](extensions.md) — extensions from git: manifest, permissions, dependency check, UI components, actions, agent launch, MCP, building, library layout.
- [`library.md`](library.md) — the harness Library: origins and their three types (knowledge, spec, freeform), the Library and Origins pages, freeform origins, the `library_*` actions.
- [`knowledge.md`](knowledge.md) — knowledge stores: layout, frontmatter, registry, project config, sync, launch prompts and context.
- [`specs.md`](specs.md) — spec origins: the OpenSpec layout, discovery, stores and the CLI's registry, new changes; spec work: starting a change from a task with its sources, the session↔change link, progress and needs-attention on the session panel.
- [`project-map.md`](project-map.md) — project maps: docs layout, the `project-map.yaml` manifest, validation, the `project-map` skill.
- [`remote.md`](remote.md) — remote control server: pairing, HTTP/WS API, TLS.
- [`claude-remote.md`](claude-remote.md) — chat view of `claude` panes for web and mobile: prompts, dialogs, transcript.
- [`mobile.md`](mobile.md) — React Native mobile client architecture (uniffi over `okena-mobile-ffi`).
- [`testing.md`](testing.md) — repo-wide test-selection rules, GPUI harness setup and the Windows terminal-title test helper.

For crate-level and module-level detail, read the `CLAUDE.md` next to the code
(`crates/*/CLAUDE.md`, `crates/okena-app/src/**/CLAUDE.md`, `web/`, `mobile/rn/`).
