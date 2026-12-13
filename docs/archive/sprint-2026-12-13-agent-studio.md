> **OUTCOME — shipped 2026-12-13 in v0.10.0.** A canvas per agent session: the agent,
> what needs you, sub-agents and agents on the same change, task, spec change,
> wireframes, PRs (open and draft as cards, the rest folded into Earlier PRs),
> CI, loop, tests, test environments and resources, each card one click from
> acting; bundled edges, lane headers, a 70 % fit floor. Shipped in v0.10.0
> (one squashed change on main). Verification:
> `cargo test --workspace` 6032 passed. Deferred: wireframes only on
> `origin/spec/<id>`, saved card positions, a web client studio.

# Sprint — Agent Studio (2026-12-13)

**Goal.** One canvas per agent session that shows everything related to it —
sub-agents, the other agents on its change, project and worktrees, task, spec
change, wireframes, PRs with CI and loop, test runs, test environments,
resources, and what needs a person — as live cards with edges, each card one
click from acting on it.

**Theme.** The session panel lists these things one section under another; at
three agents on one OpenSpec change with PRs, previews and a verify ticket,
the list no longer shows how they hang together. The studio draws the same
facts as a graph around the agent. Success: open it from a session in one
click (local or devbox), see every related entity with a status colour, the
attention items loud and next to the agent, click any card to act, and it keeps
itself current while open.

Builds on `preview/openspec-test-env` (main + `feat/openspec-tasks` +
`feat/test-environments`).

## Refs re-verified at HEAD (2026-12-13)

- ✔ The projects canvas has pan/zoom/drag and edges: `View`, `Rect`,
  `edge_curve`, `curve_point`, `content_bounds` in
  `crates/okena-app/src/views/project_canvas/model.rs:30-365`; the `Drag`
  state machine in `project_canvas/mod.rs:37-55,388-470`; `paint_stroke` in
  `project_canvas/render.rs:460-494`. Pure and window-free apart from paint.
- ✔ Everything the panel shows about a session is collected client-side from
  the workspace mirror: `AgentSessionInfo::collect`
  (`views/agent_session/model.rs:322`) — activity, report, question,
  suggestions, assets (PRs with `PrInfo::readiness` + `ci`), worktrees,
  parent/children by ticket, loop.
- ✔ Verification runs ride the mirror: `ApiProject::verification_runs`
  (`okena-core/src/api.rs:907`); `ProjectData::verification_runs` read by
  `agent_session/testing.rs:164`.
- ✔ Test environments ride the session: `AgentSessionState::test_envs`
  (`okena-core/src/harness.rs:351`), `TestEnvRecord { state, links, … }`
  (`okena-core/src/test_env.rs:796`). Being reworked on
  `feat/test-environments` — read only `state`, `links`, `checkout_id`,
  `target`, `detail`.
- ✔ A session's change status is a daemon read off the lock:
  `SpecChangeStatus` (`command_loop.rs:3416`) →
  `spec_work::change_status` (`execute/spec_work.rs:377`) →
  `okena_openspec::progress::change_status`; `source` is the change
  directory, or `origin/spec/<id>` when it only exists on the spec branch
  (`okena-openspec/src/progress.rs:203-240`).
- ✔ Who else is on the change: `sessions_on_change`
  (`execute/spec_work.rs:311`), mirror-only.
- ✔ Needs-attention for a change: `okena_core::spec_work::attention`
  (`okena-core/src/spec_work.rs:532`).
- ✔ Permission prompts and questions arrive as `AgentActivity::NeedsInput` /
  `Blocked`, decided by the daemon (`okena-core/src/agent_activity.rs:38,94`);
  answering is `AgentSendInstruction` (`agent_session/mod.rs:420`).
- ✔ A file's bytes on any daemon: `ReadPathFileBytes { root, relative_path }`
  → `{content_b64}` (`okena-files/src/project_fs.rs:226`), routed to the
  bytes client (`remote_action.rs:53`).
- ✔ Main-area hosting: `projects-container` picks harness pane → extension
  pane → extensions page → grid (`views/window/render.rs:2190-2213`).
- ⚠ Nothing records which model an agent runs; the only trace is a `--model`
  in the agent pane's launch args. The studio shows it when present.
- ⚠ Wireframes that exist only on `origin/spec/<id>` cannot be listed without
  a `git ls-tree`; out of scope (below).

## Work units

### WU1 — Shared canvas kit (S)

- **Problem.** The pan/zoom/drag machinery and edge painting live inside the
  projects canvas.
- **Scope.** Move `Rect`, `View`, `edge_curve`, `curve_point`,
  `curve_midpoint`, `content_bounds` and a generic `Drag<K>` to
  `views/canvas_kit/`; `paint_stroke` and the toolbar button too. The projects
  canvas uses them unchanged.
- **Acceptance.** The projects-canvas tests pass from their new home; the
  canvas compiles against the kit.
- **Touch points.** `views/canvas_kit/*`, `views/project_canvas/*`.

### WU2 — The studio graph, GPUI-free (M)

- **Scope.** `okena_core::agent_studio`: input facts, `assemble()` into nodes
  (kind, title, status, tone, rows, action, attention) and edges; attention
  ordering; `layout()` — the agent in the centre, lanes per kind, attention
  above it; wireframe listing from a directory listing; `model_from_args`.
- **Acceptance.** Unit tests: every kind becomes the right node and edge;
  empty inputs give the empty-state nodes; attention sorted by urgency and
  placed nearest the agent; layout has no overlaps and is stable.
- **Touch points.** `crates/okena-core/src/agent_studio.rs`.

### WU3 — `AgentStudio` read action (S)

- **Scope.** `ActionRequest::AgentStudio { project_id }` (appended last),
  answered off the workspace lock: the change status plus the change's
  `design/` wireframes. Routed in `execute`, `command_loop`, the desktop's
  id rewrite and the transport's slow bucket.
- **Acceptance.** Unit test over a temp change directory with
  `design/login.png` + `login.jsx`; the daemon gpui gate stays empty.
- **Touch points.** `okena-core/src/api.rs`,
  `okena-app-core/.../execute/spec_work.rs`, `execute/mod.rs`,
  `okena-daemon-core/src/command_loop.rs`, `okena-app/src/action_dispatch.rs`,
  `okena-transport/src/remote_action.rs`.

### WU4 — The studio view (L)

- **Scope.** `views/agent_studio/`: an entity per window that collects the
  inputs from the mirror each frame, polls `AgentStudio` + ticket states every
  3 s through the session's own client, fetches wireframe PNGs once per
  change of size/mtime, renders cards, edges, attention pulse, toolbar
  (Fit, Auto layout, zoom), legend with kind filters, and a wireframe
  lightbox. Card clicks act.
- **Acceptance.** `cargo build`; layout code reviewed against the canvas's
  coordinate rules (everything in canvas units × zoom).
- **Touch points.** `views/agent_studio/*`, `views/window/*`.

### WU5 — Entry points (S)

- **Scope.** A studio button beside the session panel's ⋯ menu and a menu
  entry; "Studio" in the panel's spec section, opening the studio on the
  change's driving session. `OverlayRequest::AgentStudio`.
- **Touch points.** `agent_session/render.rs`, `agent_session/spec.rs`,
  `okena-workspace/src/requests.rs`, `views/window/handlers.rs`.

### WU6 — Docs (S)

- `docs/reference/agent-studio.md`, indexes, project-map § The canvas points
  at the shared kit.

## Out of scope (explicit)

- Wireframes that exist only on `origin/spec/<id>`: needs a `git ls-tree` +
  binary `git show`. The node says the change has none on disk.
- Persisting card positions across restarts: positions are kept while the
  window lives; the projects canvas's per-window persistence is in
  `window-layout.json`, and a studio per session there is not worth the schema.
- Approving a permission prompt without the terminal: okena never presses keys
  in an agent's prompt for you. The card focuses the terminal.
- A studio in the web client.

## Decisions

- **Graph assembled client-side from a pure core function.** Almost every input
  is already in the mirror (`AgentSessionInfo`); only the change's files and
  its wireframes need the daemon's disk. So the daemon answers one new read
  (`AgentStudio`) and the client assembles. A daemon-built graph would have to
  re-derive the panel's facts (activity, assets) the daemon already ships.
- **Hierarchical lanes, not a force layout.** Columns by kind, the agent in the
  centre: left is *why* (spec, task, project), right is *what came out* (PRs,
  CI, tests, environments), above is *what needs you*, below is *who else*
  (sub-agents and peers). Deterministic, testable, readable at 100 %.
- **Hosted in the main area, above the grid and harness views.** One click from
  the panel; the sidebar stays, so another session is one click away. Escape
  or Close returns to what was there.
- **Spec entry point centres on the change's driving session** — the session
  on the change with no group (the one that shaped it), else the asking
  session. Every agent on the change is a node either way.
- **Wireframe images over `ReadPathFileBytes`**, cached by path + size +
  mtime, so a devbox's PNGs show and are fetched once.
- **Test environments are read only from `AgentSessionState::test_envs`** in
  the mirror, not from `TestEnvStatus`'s reply, whose shape is being reworked.

## Sequencing

WU1 and WU2 in parallel; WU3 after WU2's types; WU4 after all three; WU5
after WU4; WU6 last.

## Run log

<!-- Append as you work. -->
- WU1: the geometry went to `okena_core::canvas` rather than the app, so the
  studio's layout (in `okena-core`) can test for overlaps with the same
  `Rect`. Pointer/paint stayed in `views/canvas_kit.rs`.
- WU4: the studio reads the session's `SpecChangeStatus`-equivalent with the
  id stripped of its connection prefix. The panel's own `spec.rs` posts
  `SpecChangeStatus` with the client id unstripped; for a devbox session that
  may not resolve on the devbox. Left for `feat/openspec-tasks` to check.
- WU4: nothing is verified on screen: the UI screenshot harness is
  Linux-only and this run was on macOS. Card parts are drawn to fixed heights
  that match `node_size`, so layout arithmetic and paint agree by
  construction; colours, spacing and the pulse are unseen.
- First real use: the studio drew every PR the session ever touched (about 15
  cards, most closed) at 39 % zoom, with empty placeholders and one long
  curve per card. Fixed in a follow-up: `pr_place` keeps cards for PRs still
  in play and folds the rest into **Earlier PRs**; empty kinds are off by
  default and greyed in the legend; Fit stops at 70 % and centres on the
  agent and what needs you; edges are bundled per lane; the agent card is the
  hero; lanes have headers. See `reference/agent-studio.md`.
