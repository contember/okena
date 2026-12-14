> **OUTCOME — shipped 2026-12-13 on `feat/project-run-studio`.** A Linear
> project runs as a swarm: **Run project** on the project pane (machine,
> repository, workers, goal, agent, model) starts a run in that machine's
> automations loop, which dispatches tickets in blocked-by order up to N at a
> time, loops each to its PR goal, nests every worker under one group, holds
> QA (the `project-verify` flow on the Verify ticket, with a test environment)
> to the end, and files and dispatches fixes on a failed round, with bounded
> rounds. Pause, resume, stop, workers, retry, skip, start now, notes and
> messages; persisted in `automations_state.json`. The project studio draws
> it on the agent studio's canvas with its controls. Commits: `4eb1393e`
> plan · `c84622cb` WU1 blocked-by · `6bcabac6` WU2 model and dispatcher ·
> `a4802d08` WU3 daemon · `14c6e0b0` WU4 Run project · `827f3ecc` WU5
> project studio · `0ac3f0c2` test fix · WU6 docs (this commit).
> Verification: `cargo clippy --workspace --all-targets -D warnings` clean;
> tests of okena-core (629), okena-tasks, okena-automations, okena-knowledge
> (153), okena-daemon-core, okena-app-core, okena-transport, okena-workspace
> and okena-app pass; the gpui gate prints nothing. Deferred: the Library spec
> card's **Change studio** opening the project studio; web and mobile UI;
> cancelling agents on Stop; runs over several repositories; blockers from
> providers other than Linear; a live end-to-end run against Linear (all
> provider tests are mock HTTP).

# Sprint — Project runs and the project studio (2026-12-13)

**Goal.** One click runs a swarm of agents that implements a whole Linear
project / OpenSpec change — building, testing, QA — and a studio canvas shows,
controls and steers it.

**Theme.** Today the pieces exist (`/build` files a project with a ticket per
task group and a Verify ticket, the label intake starts tickets, loops carry
PRs to a goal, test environments and test plans prove work), but nothing ties
them into one run: no button, blocked-by relations are ignored, the Verify
ticket is not held until the rest lands, and there is no single picture. The
batch is done when a project run started from the Tasks view dispatches its
tickets in dependency order up to N at a time, holds QA to the end, files and
dispatches fixes on a failed QA, can be paused/steered, survives a restart, and
is drawn on a canvas with its controls.

## Refs re-verified at HEAD (2026-12-13)

- ✔ The intake decides eligibility purely (`eligible`) and the daemon starts a ticket through `task_start_work` over the self bridge — `crates/okena-automations/src/intake.rs:152`, `crates/okena-daemon-core/src/automations/intake.rs:233`.
- ✔ The intake's session/PR outcome table lives inline in the daemon's `reconcile`, not in the pure crate — `crates/okena-daemon-core/src/automations/intake.rs:388-457`.
- ✔ The intake never looks at blockers; it sorts by `updated_at` and takes `max_concurrent` — `crates/okena-daemon-core/src/automations/intake.rs:96-115`.
- ✔ State is one JSON file, every field `#[serde(default)]` — `crates/okena-automations/src/state.rs:16-29`.
- ✔ The automations minute returns early when `automations.enabled` is false — `crates/okena-daemon-core/src/automations/mod.rs:234`.
- ✔ A loop needs `automations.loops.enabled` — `crates/okena-daemon-core/src/automations/loops.rs:472`; its phase and PR are mirrored on the session (`AgentSessionState::looped`, `crates/okena-core/src/agent_loop.rs:84-104`).
- ✔ Linear's project is read in one `ProjectDetail` query with no relations — `crates/okena-tasks/src/providers/linear.rs:260-287`. Mock HTTP tests already exist (`linear.rs` `mock_tests`).
- ✔ `TaskStartWork` takes `note`, `model`, `agent_command`, `started_by` — `crates/okena-core/src/api.rs:2173-2251`; `AgentSetStartedBy` nests an existing session — `api.rs:3097`.
- ✔ `ActionRequest`'s last variant is `AgentStartInGroup` — `crates/okena-core/src/api.rs:3731`.
- ✔ Agent groups: `started_by` is precedence 1 of `agent_tree::arrange` — `crates/okena-state/src/agent_tree.rs:84`, `docs/reference/agent-status.md#agent-groups`.
- ✔ Verification runs are kept per session (`ProjectData::verification_runs`, `VerificationRun::verdict`) — `crates/okena-state/src/workspace_data.rs:748`, `crates/okena-core/src/api.rs:1395`.
- ✔ The studio graph, layout, routes and fit are pure in `okena_core::agent_studio` (`assemble` :659, `layout` :1838, `routes` :1988, `fit_view` :2157); the view centres on one session (`crates/okena-app/src/views/agent_studio/mod.rs`), opened through `OverlayRequest::AgentStudio { project_id, for_change }` (`views/window/handlers.rs:177-240`).
- ⚠ "Change studio" centres on the session driving the change, not on the change (`handlers.rs:215`); a change with no session has no studio.

## Work units

### WU1 — Blocked-by from Linear (S)

- **Problem.** No provider call returns relations.
- **Scope.** `TaskBlocker { task, blocker, blocker_key, blocker_state }` in `okena_core::tasks`; `TaskProvider::group_blockers(axis, group_id)` (default Unsupported); Linear: one `ProjectBlockers` query over the project's issues' `inverseRelations` of type `blocks`.
- **Acceptance.** Mock-HTTP test: one request, `blocks` kept, other types dropped, blocker outside the project kept with its state.
- **Touch points.** `crates/okena-core/src/tasks.rs`, `crates/okena-tasks/src/provider.rs`, `crates/okena-tasks/src/providers/linear.rs`.

### WU2 — The run model and the dispatcher, pure (M)

- **Problem.** Nothing decides what to start next across a project.
- **Scope.** Wire types in `okena_core::project_run` (`ProjectRunSpec`, `ProjectRun`, `RunTicket`, `TicketPhase`, `RunStatus`, `QaState`, `RunControl`). Decisions in `okena_automations::project_run`: `merge_tickets` (provider list → run tickets, Verify told apart, new tickets after QA failed become fixes), `follow` (session + loop + provider state → phase), `plan` (what to start, in order, within parallelism; when QA starts, re-runs or the run ends), `control` (pause/resume/stop/parallel/retry/skip/start-now/note). The intake's session/PR outcome table moves to `okena_automations::intake::outcome` and both use it.
- **Acceptance.** Unit tests: dependency order, parallelism cap, blocker outside the run, intake-owned ticket left alone, QA held until builds done, QA failure → fix → QA again, retries bounded, pause/stop, retry/skip/start-now, notes.
- **Touch points.** `crates/okena-core/src/project_run.rs`, `crates/okena-automations/src/project_run.rs`, `crates/okena-automations/src/intake.rs`, `crates/okena-automations/src/state.rs`.

### WU3 — The daemon runs it (M)

- **Scope.** `automations/project_run.rs`: each minute (and on any run action) per active run: read `group_detail` + `group_blockers` off the loop, follow sessions, start tickets through `task_start_work` with the run's model/agent and a note (`project-run-note` partial: the run, its notes), loop each on the goal, nest each under the run's lead session (`AgentSetStartedBy`), label `okena:running`/`done`/`failed` like the intake. QA: `task_start_work` on the Verify ticket with the `project-verify` flow as its note, then `TestEnvStart` for the session; follow its newest verification run; on fail, wait for the agent's fix tickets, else file one (`create_task` in the project); when fixes are done, send `project-verify-again` to the QA session (or start it again). Intake skips tickets an active run owns. New actions `ProjectRunStart`, `ProjectRunStatus`, `ProjectRunControl`; persisted in `automations_state.json` (`runs`).
- **Acceptance.** Daemon unit tests of the glue that is pure (reply parsing, note rendering); `cargo test -p okena-daemon-core`; gate.
- **Touch points.** `crates/okena-daemon-core/src/automations/{mod,intake,project_run}.rs`, `command_loop.rs`, `crates/okena-core/src/api.rs`, `crates/okena-app-core/.../execute/mod.rs`, `crates/okena-app/src/action_dispatch.rs`, knowledge flows/partials.

### WU4 — Run project from the Tasks view (S)

- **Scope.** **Run project** on the project pane (and the SPEC card there): a small form (machine, repository, max parallel, goal, agent, model) → `ProjectRunStart` to that machine; a RUN section with status, counts and Pause/Resume/Stop, and **Open studio**. Older daemon → "update okena on that machine".
- **Touch points.** `crates/okena-app/src/views/harness/project_detail.rs` (+ a new `project_run.rs` beside it).

### WU5 — The project studio (L)

- **Scope.** `okena_core::project_studio`: `assemble(input) -> StudioGraph` and `layout` (rows per ticket: ticket → agent → PR → CI/loop; QA row last; run, spec, needs-you, resources in the left lane) reusing `StudioNode`/`StudioEdge`/`routes`/`fit_view`. New node kinds `Run`, `Ticket`, new actions for run controls. The `AgentStudio` view gains a second centre (`Centre::Run`), polling `ProjectRunStatus`, with run controls in the toolbar, per-ticket Retry/Skip/Start now, Message, Add note. Entry points: project pane, the RUN section, the SPEC section's **Change studio** when the change has a run.
- **Acceptance.** Pure tests: one card per ticket, blocked-by edges, ticket → agent → PR, QA depends on all, needs-you for failed tickets and waiting agents, layout rows do not overlap.
- **Touch points.** `crates/okena-core/src/project_studio.rs`, `crates/okena-core/src/agent_studio.rs`, `crates/okena-app/src/views/agent_studio/*`, `views/window/handlers.rs`, `okena-workspace` requests.

### WU6 — Docs (S)

- `docs/reference/automations.md` (Project runs), `agent-studio.md` (project studio), `specs.md` (Run project on the project pane), `knowledge.md` (flows/partials), daemon `CLAUDE.md` file table.

## Out of scope (explicit)

- Running several repositories in one run: a run's tickets start in one repository (the run's), as the intake does per team.
- Cancelling agents on Stop: Stop ends dispatching; running agents and their loops are left to finish or be stopped by hand.
- The web and mobile clients: the actions are there, no UI.
- A run on a provider other than Linear: the dispatcher is provider-neutral but only Linear reports blockers.

## Decisions

- **Code, not a model, dispatches** (like loops): ordering, concurrency and QA gating are deterministic and tested; agents only build, test and file fixes.
- **The group is `started_by` the run's lead session** (the first worker it starts), set with `AgentSetStartedBy` after each start, so a run reads as one entry in the Agents list without an extra umbrella agent burning tokens. The run id is kept on the run, not on the sessions.
- **Ticket done follows the goal through the loop**: a loop phase `merged` (or `done` for `reviewed`), or the ticket closed in Linear. No extra `gh` calls: the loop already reads the PR.
- **Runs pause with `automations.enabled: false`**, like loops; starting one on a machine with automations or loops off is refused with the reason.
- **Labels as the intake writes them** (`<prefix>:running/done/failed`), so the intake and other machines leave the run's tickets alone; the intake also skips tickets an active run owns.

## Sequencing

WU1 → WU2 → WU3 → WU4 (Part A, committed per WU) → WU5 → WU6. WU1 and the
okena-core half of WU5 are independent; the rest is serial.

## Run log


- **WU2 deviation:** the intake's outcome table was not moved into a pure
  `intake::outcome`. A run follows its tickets through their loop phase
  (the loop already reads the PR), so the two tables decide different
  things; the run reuses only the intake's label constants,
  `outcome_labels` and `team_of`.
- **Fix tickets land in the project:** Linear's `create_task` takes a team
  only, so `TaskDraft` gained `group_id` (sent as `projectId`), and the run
  also merges the Verify ticket's sub-issues, which catches fixes the QA
  agent files under it.
- **Status without waiting:** `ProjectRunStatus` is answered from a snapshot
  the loop publishes on save; asking the loop would block behind a busy
  minute.
- **Provider names differ per machine:** a run started from a client whose
  task connection is named differently on the target machine falls back to
  that machine's Linear connection.
- **WU5 shape:** node kinds `Run` and `Worker` were added (not `Ticket`;
  tickets are `Task` cards). The project studio has its own layout (bands by
  blocked-by depth, chains per ticket) instead of the agent studio's lanes.
- **Not done:** the Library spec card's "Change studio" still centres on the
  change's session, not on the project studio; the studio is opened from the
  project pane and from a task's detail.
