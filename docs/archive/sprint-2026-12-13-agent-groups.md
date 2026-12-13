> **OUTCOME — shipped 2026-12-13.** Agents on one piece of work are one
> group in both Agents views: sessions grouped by who started them (also the
> explicit umbrella), their task's parent, the same task or the same OpenSpec
> change; agents opened in a session's other panes are pane agents with their
> own state and report, lines under the session's card. Folding a group hides
> only its quiet members; the Active view lists groups placed by their
> strongest member. "New agent on this spec / task / beside it" in the sidebar
> card menu, the session panel's ⋯ menu and the spec card's ⋯ menu starts
> another agent in the group (`AgentStartInGroup`). Commit map: WU1 → 1a0a7c94,
> WU2 + WU3 (daemon, wire, action) → 6f3a02d2, WU4 (+ WU3 entry points) →
> 6d257d8e, WU5 → the docs commit that archived this file. Verification:
> `cargo clippy --workspace --all-targets -- -D warnings` clean; tests green
> for okena-state (236), okena-core (613), okena-cli, okena-app-core (420),
> okena-daemon-core (481), okena-workspace (664), okena-views-sidebar (111),
> okena-app (571), okena-transport (99); the daemon gpui gate prints nothing.
> Deferred: moving a pane agent into a session of its own, a per-pane session
> panel and usage, grouping in the studio / web / mobile clients, and a
> remembered "expanded" state per group (the existing fold set is reused).

# Sprint — Agent groups (2026-12-13)

**Goal.** Several agents on one piece of work — a project, an OpenSpec change,
a task — read as one group in the sidebar, each keeping its own terminal,
state and session panel; and an agent opened inside another session's window
becomes an agent of its own, grouped with that session.

**Theme.** Today one session is assumed to run one agent, and two sessions on
the same change are unrelated rows. Success: start a second agent on a spec
from its session, see both under one entry; split the orchestrator's pane and
run `claude` there, and it shows up as its own agent with its own state under
the orchestrator's card, in both the Active view and the by-project view.

## Refs re-verified at HEAD (2026-12-13)

- ✔ An agent session is a project (`ProjectData`) whose layout marks one pane
  as the agent's (`LayoutNode::Terminal { agent: true }`,
  `okena-layout/src/lib.rs:690` `agent_terminal_path`).
- ✔ `ProjectData::started_by` already nests a session under another in the
  grouped Agents list (`okena-state/src/agent_tree.rs:63` `arrange`), set by
  `okena_start_work`, the orchestrator and `AgentSetStartedBy`
  (`okena project nest`). Two sessions on one task are siblings
  (`agent_tree.rs:64`); sessions on one spec change are unrelated.
- ✔ The Active view is flat: "pins and sub-agent nesting do not apply"
  (`okena-views-sidebar/src/sidebar/active_agents_view.rs:83`).
- ⚠ A session card's state is the activity of the *first* live terminal that
  has one (`agents_section.rs:221` `find_map`), not the agent pane's: a second
  agent in the window can take over the card.
- ⚠ The daemon applies the session's MCP report (`AgentSessionState::state`)
  to *every* agent terminal of the project
  (`okena-daemon-core/src/agent_activity.rs:120`), and any input in any pane
  clears the session's question (`:135`).
- ⚠ A terminal counts as an agent only by its launch command or a title that
  starts with the command (`okena-core/src/agents.rs:53` `detect_agent`). A
  `claude` typed into a split of a session runs on the default shell and
  titles itself with its task, so the daemon publishes no activity for it.
- ⚠ `okena_report_status` from that pane resolves to the window's session and
  overwrites the session agent's own status (`okena-cli/src/mcp.rs:1256`).
- ✔ The AGENTS section lists only panes "that belong to no agent session"
  (`docs/reference/agent-status.md`), so a pane agent inside a session is in
  no list at all. Resume per pane already works: `pending_agent_resume` is
  per leaf (`execute/session.rs:196`).

## Work units

### WU1 — Grouping model, pure (M)

- **Problem.** No notion of "these sessions are one piece of work" beyond
  `started_by`, and the Active view ignores even that.
- **Scope.** `agent_tree::arrange` groups, in precedence: who started it
  (`started_by`, also the explicit umbrella), the agent on its task's parent,
  then the earliest session on the **same task**, then the earliest session on
  the **same spec change** — the derived ones only on the same machine and
  only under a session that has no stronger parent itself (no cycles). New
  `okena-state/src/agent_groups.rs`: split a depth list into groups, the
  group's lead (strongest tier, most recent, first), the group's Active-view
  entry, which members a folded group still shows (anything not idle), and
  which pane of a session is its own agent and which are pane agents.
- **Acceptance.** Unit tests in `agent_tree.rs` and `agent_groups.rs`.
- **Touch points.** `okena-state/src/{agent_tree,agent_order,agent_groups,lib}.rs`.

### WU2 — Pane agents in the daemon (M)

- **Problem.** See the four ⚠ above.
- **Scope.** A pane of a session other than its agent pane is an agent when
  its command/title says so, its foreground process is a known agent, it sent
  a native hook event, or it carries an OSC agent status
  (`okena_core::agents::detect_pane_agent`, pure). The session's report applies
  to its own agent pane only; a pane agent's `okena_report_status` is kept per
  pane (`AgentSessionState::panes`, `AgentReportStatus::terminal_id`) and
  applies to that pane. Closing a pane drops its report.
- **Acceptance.** Tests in `agent_activity.rs` (a split's report is its own,
  the session's report stays on the agent pane) and `tasks.rs` routing.
- **Touch points.** `okena-core/src/{agents,harness,api}.rs`,
  `okena-daemon-core/src/agent_activity.rs`, `okena-app-core/.../tasks.rs`,
  `okena-cli/src/mcp.rs`.

### WU3 — Start another agent in a group (M)

- **Scope.** `ActionRequest::AgentStartInGroup { project_id, agent_command }`
  (appended): a new session in the same directory, on the same task (linked,
  not a work session), carrying the spec link, nested under the group's
  umbrella through `started_by`, briefed to work alongside the group when it
  has a spec or task, bare otherwise. Entry points: the session panel's ⋯ menu
  ("New agent on this spec" / "on this task" / "in this group") and the
  sidebar card's right-click menu. An older daemon gets the usual
  "update it" message.
- **Acceptance.** Execute test: the new session is nested, carries the link,
  runs in the same directory.
- **Touch points.** `okena-core/src/api.rs`, `okena-app-core/.../execute/{mod,tasks}.rs`,
  `okena-transport/src/remote_action.rs`, `okena-app/src/action_dispatch.rs`,
  `okena-app/src/views/agent_session/{mod,render}.rs`,
  `okena-views-sidebar/src/sidebar/agents_section.rs`.

### WU4 — Sidebar (M)

- **Scope.** A card's state is its agent pane's. Pane agents are lines under
  their session's card (state dot, agent name, pane name, state), click
  focuses the pane. Grouped members hang off the card as today; folding a
  group hides only idle members, so an agent that needs you or works is never
  folded away. The Active view lists groups: placed by the strongest member,
  the umbrella's card first, members as lines.
- **Acceptance.** Pure parts tested in WU1; build + clippy.
- **Touch points.** `okena-views-sidebar/src/sidebar/{agents_section,active_agents_view}.rs`,
  `okena-views-sidebar/src/agent_card.rs`.

### WU5 — Docs (S)

- `docs/reference/agent-status.md` (groups, pane agents, both views),
  `docs/reference/specs.md` (another agent on a spec), CLI `CLAUDE.md` if the
  MCP payload changes.

## Out of scope (explicit)

- Moving a pane agent out into a session of its own (its own project and
  panel): it stays where the user opened it; its line focuses its pane.
- A per-pane session panel and per-pane usage/tokens: usage stays per session.
- Grouping in the agent studio, the web client and mobile.
- Persisted "expanded by default" state for groups: the existing fold set is
  reused.

## Decisions

- **The explicit umbrella is `started_by`.** It already nests sessions, is
  mirrored with remote id translation and is what `okena project nest` sets;
  a second field would be a second way to say the same thing. Consequence: the
  umbrella's agent may message the members (the existing "sessions it
  started" rule), which is what coordination wants.
- **Derived groups are deterministic**: anchor = earliest session (workspace
  order) on the same task, else on the same spec change, on the same machine.
- **A pane agent is not a project.** It is a member of its window's group with
  its own state and report, keyed by terminal id.

## Sequencing

WU1 → WU2 → WU3 → WU4 → WU5; WU2 and WU3 share the wire commit.

## Run log

- A hook event was first counted as a pane-agent signal, but it is sticky
  until the pane closes (no exit event) and broke "a plain shell has no agent
  activity"; dropped. Only the foreground process and a live agent status
  count, plus the launch/title as before.
- Grouping two sessions on one task (with no parent task) changed the order
  of agents under a shared worktree in the Projects tree; the `agent_links`
  tests that relied on siblings now use distinct tasks, and one asserts the
  new grouped order.
- The spec card's actions gained `SpecAction::NewAgent` (okena-core
  `spec_card.rs`), offered whenever the link names a change, inherited or not.
