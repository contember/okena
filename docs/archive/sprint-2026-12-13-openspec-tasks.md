> **OUTCOME — shipped 2026-12-13 in v0.10.0.** Starting an OpenSpec change from the New
> task form through the repository's own `/build` (sources compiled into the
> brief as links), the session ↔ change link (`SpecLink`, `okena_report_spec`,
> inherited by sub-agents), deterministic spec detection plus a headless Haiku
> classifier, Link existing… / Create spec from this session / Make this a task,
> spec chips on sidebar cards and Tasks rows, and the clickable SPEC card on the
> session panel. Shipped in v0.10.0 (one squashed change on main).
> Verification: `cargo test --workspace` 6032 passed (preview branch), gpui gate
> empty. Deferred: an okena-side notification when a change needs input (waits
> for the todo/notification work), a retro mode in a repository's `/build`, a
> repository picker for Create spec, wireframes only on `origin/spec/<id>`.

# Sprint — OpenSpec tasks (2026-12-13)

**Goal.** A task can start through a repository's own OpenSpec process
(`/idea`, `/build`), with its sources compiled into the brief, and every agent
on that change shows which change and task group it is on, how far the change
is, and when the change needs a person.

**Theme.** A repository can ship its own OpenSpec workflow as agent skills
(say, `.claude/skills/build/SKILL.md`): `/build` interviews, writes `openspec/changes/<id>` on a
`spec/<id>` branch, creates a Linear project with one ticket per task group
plus a Verify ticket, and dispatches agents (one ticket, one PR); the human
tests; `/build <id>` archives. Linear owns status, owner and dates;
`openspec/` owns why and what. Okena replaces cmd-twr as the dispatcher, so
okena has to start that flow, carry its sources, and show its state without
re-implementing the skills. Success: an operator starts a spec from the New
task form with a meeting link and a Slack link, the agent runs the repo's
`/build`, and every session on that change (the shaping one, the ticket
agents, their sub-agents) shows the change, its group, `tasks.md` progress,
the Linear tickets' states, and a "needs you" line when a ticket asks, the
Verify ticket waits, or an agent on it is blocked.

## Refs re-verified at HEAD (2026-12-13)

- ✔ New task form: title, description, kind, team; "File it" or an agent
  drafting through the `task-create` flow rendered client-side —
  `crates/okena-app/src/views/harness/new_task_form.rs:138`, `:572`.
- ✔ Library "New change" scaffolds `.openspec.yaml` + stub proposal and starts
  a `SpecDraft` session — `crates/okena-app-core/src/workspace/actions/execute/specs.rs:775`.
  It scaffolds the change itself, which conflicts with `/build` running
  `openspec new change` on its own `spec/<id>` branch, so it is not the path
  for a repo with its own workflow.
- ✔ A spec session is recognised by `ProjectData::spec_change` and
  `AgentPurpose::SpecDraft { root, change }` —
  `crates/okena-state/src/workspace_data.rs:566`, `crates/okena-core/src/harness.rs:415`.
- ✔ Agent-reported state lives on `AgentSessionState`, `Default`-derived, and
  is merged field by field (`report_status` keeps assets, loop) —
  `crates/okena-core/src/harness.rs:309`, `execute/tasks.rs:3054`.
- ✔ Sub-agents are linked by `ProjectData::started_by` —
  `crates/okena-state/src/workspace_data.rs:548`.
- ✔ `TaskGetMany` accepts Linear keys ("a key still works, at a round trip
  each") and returns labels — `crates/okena-tasks/src/providers/linear.rs:1218`.
- ✔ Launch flows are a closed set with a variables contract —
  `crates/okena-knowledge/src/prompts/flows.rs:22`.
- ✔ Daemon runs disk/git reads off the workspace lock on the blocking pool
  (`ProjectMapRead`, Library) — `crates/okena-daemon-core/src/command_loop.rs:3304`.
- ⚠ The agent-session panel already shows a `CHANGE` heading for `Spec`
  sessions, but only the change id, nothing from disk —
  `crates/okena-app/src/views/agent_session/render.rs:812`.
- ⚠ The `/build` skill dispatches with `cmd-twr:build-n-merge` and flags
  `cmd-twr:needs-you`; okena's intake uses `okena:build` /
  `okena:running|done|failed` (`docs/reference/automations.md`). Both prefixes
  are read for attention.

## Work units

### WU1 — Spec work model, sources, attention (S)

- **Problem.** Nothing ties a session to an OpenSpec change unless okena
  scaffolded it; there is no type for a change's progress or its sources.
- **Verify first.** No `SpecLink` / `SpecSource` type in `okena-core`.
- **Scope.** `okena_core::spec_work`: `SpecLink` (root, change, group, ticket,
  Linear project, Verify ticket, phase, title), `SpecPhase`, `SpecSource` +
  `parse_sources` (URLs by kind: Granola, Slack, Notion, Linear, GitHub; the
  rest is a pasted note) + `compile_sources` (the brief's Sources block),
  `change_from_brief` (the `/build` agent-brief line), `SpecChangeStatus` /
  `SpecGroup` wire types, and `attention` over the change, its tickets and its
  sessions. `AgentSessionState::spec`.
- **Acceptance / witness.** Unit tests in `spec_work.rs`.
- **Touch points.** `crates/okena-core/src/spec_work.rs`, `harness.rs`.

### WU2 — Read a change's progress from disk (S)

- **Problem.** Progress is `tasks.md` checkboxes per `## N.` group, and the
  newest version may exist only on `origin/spec/<id>`.
- **Scope.** `okena_openspec::progress`: parse `tasks.md` groups (`Linear:`,
  `Touches:`, `Proves:`, `Model:`, `Cancelled:` bullets, `- [x]` tasks), the
  proposal title, find the change in candidate roots (active, archived,
  `.claude/worktrees/spec-<id>`), fall back to `git show origin/spec/<id>:…`.
  `okena_openspec::workflow`: detect a repo's `/build` and `/idea` skills and
  `scripts/openspec.sh`.
- **Acceptance / witness.** Unit tests on fixtures in `progress.rs`, `workflow.rs`.
- **Touch points.** `crates/okena-openspec/src/{progress,workflow}.rs`.

### WU3 — Start a spec from a task (M)

- **Problem.** The New task form cannot start the repo's OpenSpec process.
- **Scope.** Flow `spec-build` (template + vars: title, description, sources,
  root_path, workflow, kind, context). `ActionRequest::SpecBuildStart` starts a
  session in the spec root, rendered with the repo's workflow (run `/build` when
  the repo has it, else the OpenSpec CLI + okena's MCP for Linear), linked to
  the change through `AgentSessionState::spec`. New task form gains a
  "Through OpenSpec" switch: a spec-root picker and a Sources box.
- **Acceptance / witness.** Flow contract test (`flows.rs` /`defaults.rs`
  existing tests cover every flow); `compile_sources` tests; manual run.
- **Touch points.** `okena-knowledge/src/prompts/*`, `okena-core/src/api.rs`,
  `okena-app-core/.../execute/spec_work.rs`, `new_task_form.rs`, `harness/mod.rs`.

### WU4 — Agents report and inherit the spec link (S)

- **Problem.** Only the agent knows the change id `/build` picked, its group
  and ticket; a ticket agent started by the intake is not linked at all.
- **Scope.** MCP `okena_report_spec` → `AgentReportSpec` (merges fields).
  Task start links a session whose ticket description names a change
  (`Part of OpenSpec change \`<id>\``). A session without its own link uses its
  `started_by` parent's, then `spec_change`. `okena_list_sessions` carries each
  session's link so the orchestrator sees which change it is on.
- **Acceptance / witness.** Link-resolution unit test; MCP tool list test.
- **Touch points.** `okena-cli/src/mcp.rs`, `execute/{mod,spec_work,tasks}.rs`,
  `automations/orchestrator.rs`.

### WU5 — Spec status in the session panel, with attention (M)

- **Problem.** No visual of a change without opening the Library.
- **Scope.** `SpecChangeStatus { project_id }` answered on the blocking pool.
  `agent_session/spec.rs`: a SPEC section (change title, phase, this session's
  group, per-group progress bars with ticket key and Linear state, the Verify
  ticket) and a needs-attention banner from `spec_work::attention`. Ticket
  states through `TaskGetMany`. Refreshed every 30 s while shown.
- **Acceptance / witness.** `attention` tests; manual check.
- **Touch points.** `crates/okena-app/src/views/agent_session/spec.rs` (new),
  one call in `render.rs`, one field in `mod.rs`; `command_loop.rs`.

### WU6 — Docs (S)

- `docs/reference/specs.md` (Spec work), `agent-status.md` (`okena_report_spec`).

## Out of scope (explicit)

- **A specs harness page.** Rejected by the user; the session panel is the view.
- **Calling Slack, Notion, Granola or Linear APIs from okena for sources.**
  The agent fetches URLs with its own MCP connectors; okena only lists them.
- **Context picker in the New task form.** The Library's launch-context picker
  is not wired into this form yet; the Sources box covers pasted text and URLs.
- **Sidebar badge per change / change-level notifications.** Attention reaches
  the sidebar the existing way: the agent reports `needs_input` /
  `ready_for_review` (the brief tells it to). A daemon-side poller that raises a
  toast when a ticket gains `needs-you` is deferred.
- **Steering buttons on the spec section** (answer a ticket's question, accept
  the Verify, run `/build <id>`) beyond sending the suggestion through the
  agent's existing suggestions. Deferred.
- **Dev server / preview / test environment buttons.** Owned by the parallel
  dev-server work; the spec section links nothing it would own.
- **A todo list and notifications in okena** for changes that need input or
  are ready to test. The user wants a proper todo list and notification system
  for okena as its own later work; until then the agents' own
  `okena_report_status` reports are the signal (decided 2026-12-13).

## Decisions

- **Run the repo's own skills.** When `.claude/skills/build/SKILL.md` exists,
  the brief says "run `/build`" and passes the title, description and sources
  as its argument; okena does not scaffold the change. Without the skill the
  brief describes the same steps over `openspec` and okena's MCP task tools.
- **The link is agent-reported state.** `SpecLink` lives on
  `AgentSessionState` (not a new `ProjectData` field): it is written through
  MCP like status, dies with the session, and needs no struct-literal churn.
  okena seeds it at start (root, title, phase `shaping`).
- **Inheritance over duplication.** A sub-agent reads its parent's link unless
  it reported its own; a ticket agent is linked from its ticket's brief.
- **Sources are links.** `compile_sources` lists URLs by kind with the
  connector to read them; pasted text is given to the agent but the brief
  says the proposal's Source section carries links only (a common repository rule).
- **Attention is computed, not stored.** From the change (archived or not),
  ticket states and labels (`okena:` or `cmd-twr:` `needs-you`/`failed`),
  the Verify ticket, the agent-reported phase and the sessions' activity.
  Order: needs input > failed > ready to test > ready to archive.
- **Client polls a read action** rather than putting change progress in the
  snapshot: progress is disk and network reads, wanted only while a panel shows.

- **A repository's `/build` dispatches with okena labels** (decided
  2026-12-13). Group tickets get `okena:build-n-merge`
  or `okena:build`, questions get `okena:needs-you`, and okena's intake writes
  `okena:running`/`done`/`failed`. The intake needs triggers `build` and
  `build-n-merge` (with `"loop": "merged"`), and the labels must exist in
  Linear: okena's `edit_labels` refuses a label the team does not have.
  `cmd-twr:` labels are still read, for tickets dispatched before the switch.
- **Linear is the only tracker for spec tickets** (decided 2026-12-13). The
  panel does not use other task connections.

- **v2: detection, linking, tracked work from a session** (2026-12-13, after
  the user found nothing on unlinked sessions). The SPEC section is on every
  agent session. Detection is two passes: deterministic rules in a fixed order
  (`okena_core::spec_detect::detect`), then a headless `claude -p` haiku
  classifier, once per session on its own. Chosen over a classifier *session*:
  a session would clutter the sidebar and need MCP to answer; a print run is
  invisible, cheaper, and never touches the user's chat. Thresholds: ≥ 0.8
  auto-link (undoable), ≥ 0.45 suggest. Detection starts when the panel first
  shows an unlinked session, not for every session in the background, so the
  model is not run on sessions nobody looks at.
- **Retro spec and task are agent flows** (`session-to-spec`,
  `session-to-task`), briefed with the session's work; a repository's `/build`
  may have no retro mode, so the brief says how to adapt it. The agents link the original
  session with `okena_report_spec` + `session`.
- **Spec links only add fields**: `SpecLink::source`,
  `AgentSessionState::spec_detect`; `SpecLink::name()` falls back to the
  ticket for a ticket-only link.

## Sequencing

WU1 → WU2 → (WU3 ∥ WU4) → WU5 → WU6. WU3 and WU4 share `api.rs` additions,
which are appended at the end of `ActionRequest`.

## Run log

<!-- Append as you work. -->

- WU1–WU6 landed as planned. Deviations:
  - **Words in code.** `SourceKind::reader()` (how to read a Slack link, a
    Notion page…) and the `Type: <kind>` line are worded in Rust
    (`okena_core::spec_work`, `execute/spec_work.rs`), against the rule in
    `knowledge.md#partials` that every sentence to an agent is a partial. The
    sources heading and both workflow notes are partials. Follow-up: one
    `spec-source-<kind>` partial per kind.
  - **Ticket provider is fixed to `linear`** in the panel's ticket fetch
    (`agent_session/spec.rs`), since `/build` files in Linear. A change filed
    in Azure DevOps shows its groups without ticket states.
  - **Attention counts reported agent state**, not the daemon's live
    activity, for agents on the change (`sessions_on_change`): a session
    sitting on a permission prompt without reporting does not count.
  - Not run end to end against a real repository's `/build` (no live run here);
    covered by unit tests and a build. First real run is the test.
- v2 deviations:
  - The classifier always runs `claude` (the harness's agent may be another
    CLI); without `claude` on PATH detection ends `failed` with the reason.
  - `spec_from_session` in-lock (generic path) reads git only, not PR bodies;
    PRs are listed by URL. It writes the spec in the first root with
    `openspec/`; no root picker yet in the panel.
  - The client posted `spec_change_status` with the client's project id; a
    remote session's id carries the connection prefix. Fixed: every spec
    action from the panel strips it (`daemon_project_id`).
