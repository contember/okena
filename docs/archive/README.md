# archive

Shipped sprints (each carrying its `OUTCOME` header — that's the record) and the
rare backlog/spec item with standalone reference value. Items arrive here by
`git mv`; they are **not** edited afterward.

**Default is delete, not archive.** The archive is not a graveyard for everything
that ships — only what genuinely helps a future reader. The git log holds the rest.

<!-- optional: group by date or theme as it grows; one line per entry -->

- [`headless-migration.md`](headless-migration.md) — the two-process daemon migration, shipped 2026-06-29. Kept for the phase-by-phase commit map and the data-vs-presentation split rationale; §4-§10 are the superseded original plan. The durable *why* is [ADR-0001](../decisions/0001-headless-two-process-daemon.md).
- [`sprint-2026-10-20-whats-new.md`](sprint-2026-10-20-whats-new.md) — in-app release notes from GitHub Releases with a one-time post-update toast, shipped 2026-10-21. Kept for the commit map and the review fixes (daemon-side cache, version skew between desktop and daemon).
- [`sprint-2026-10-20-terminal-status-board.md`](sprint-2026-10-20-terminal-status-board.md) — the status board, shipped 2026-10-21 as project / worktree statuses with status lanes in the main area. Kept for the run log of its two design pivots (per-terminal → per-project; modal kanban board → lanes). How it works now: [status-board.md](../reference/status-board.md).
- [`sprint-2026-12-13-openspec-tasks.md`](sprint-2026-12-13-openspec-tasks.md) — OpenSpec changes started from the New task form, the session ↔ change link with detection, the SPEC card, shipped 2026-12-13 in v0.10.0. Kept for the commit map and the decisions in its run log.
- [`sprint-2026-12-13-test-environments.md`](sprint-2026-12-13-test-environments.md) — dev servers and previews of an agent's checkout from the session panel and MCP, with detection and live health, shipped 2026-12-13 in v0.10.0. Kept for the commit map and the decisions in its run log.
- [`sprint-2026-12-13-agent-studio.md`](sprint-2026-12-13-agent-studio.md) — a canvas per agent session with everything related to it, shipped 2026-12-13 in v0.10.0. Kept for the commit map and the decisions in its run log.
- [`sprint-2026-12-13-sidebar-active-agents.md`](sprint-2026-12-13-sidebar-active-agents.md) — the sidebar's Active agents view and the three emphasis tiers on agent cards, shipped 2026-12-13 in v0.10.0. Kept for the commit map and the decisions in its run log.
- [`sprint-2026-12-13-opencode-agent.md`](sprint-2026-12-13-opencode-agent.md) — OpenCode as a first-class agent, shipped 2026-12-13 in v0.10.0. Kept for the commit map and the decisions in its run log.
- [`sprint-2026-12-13-agent-groups.md`](sprint-2026-12-13-agent-groups.md) — agent groups: several agents on one task or spec change as one entry, pane agents opened in a session's window, "New agent on this spec", shipped 2026-12-13. Kept for the commit map and the decisions in its run log. How it works now: [agent-status.md § Agent groups](../reference/agent-status.md#agent-groups).
- [`sprint-2026-12-13-project-run-studio.md`](sprint-2026-12-13-project-run-studio.md) — project runs (a Linear project's tickets built by agents in blocked-by order, QA last, fixes dispatched) and the project studio, shipped 2026-12-13. Kept for the commit map and the deviations in its run log. How it works now: [automations.md § Project runs](../reference/automations.md#project-runs), [agent-studio.md § Project studio](../reference/agent-studio.md#project-studio).
- [`sprint-2026-12-14-wireframes.md`](sprint-2026-12-14-wireframes.md) — wireframes as a session resource: records with revisions and review, Create wireframe with detection, the devbox relay, project-run gating, sharing to Linear, shipped 2026-12-14. Kept for the commit map and the decisions. How it works now: [wireframes.md](../reference/wireframes.md).
