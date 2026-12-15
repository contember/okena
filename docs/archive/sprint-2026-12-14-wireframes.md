> **OUTCOME (2026-12-14).** Shipped on `feat/wireframes`, all eight WUs.
>
> | Commit | WU |
> |---|---|
> | `86683742` | plan |
> | `0113619d` | WU1 core types, pure rules, wire variants, settings, run gate field |
> | `57821602` | WU3 `wireframe-create` flow and the `wireframe-*` partials |
> | `8935a452` | WU5 Linear `fileUpload` + PUT |
> | `5f86fef6` | WU2/WU3/WU6 daemon actions, MCP tools, project-run gate |
> | `27b15e1f` | WU4/WU7 studio and project studio cards, panel and task detail sections, Create wireframe, devbox relay, Open in OpenPencil |
> | `6c13051d` | prompt waits (needs-you), `/build` wireframe decision |
> | (docs) | WU8 `reference/wireframes.md`, agent-studio, specs, knowledge, automations, crate CLAUDE.mds |
>
> Verification: `cargo clippy --workspace --all-targets -D warnings` clean;
> okena-core 660, okena-daemon-core 664 (incl. 8 wireframe), okena-knowledge
> 155, okena-automations 102, okena-cli 173, okena-app 590 tests pass; the
> daemon GPUI gate prints nothing.
>
> Deferred: project-map packages as a detection signal; the panel and task
> detail detect without changed files (the studio has them); per-screen
> Request changes outside the studio's answer box; Approve from the lightbox
> of a project studio card (it opens the session's studio).

# Sprint — Wireframes as a session resource (2026-12-14)

**Goal.** A wireframe is a first-class resource of an agent session, like a
test environment or a PR: agents register it, a person reviews it in okena
(approve / request changes), the agent is told, and work that needs one waits
for approval.

**Theme.** Today a wireframe is only a picture okena happens to find in a
change's `design/` folder. Everything around it — who drew it, which revision
this is, whether a person looked at it, whether the implementing agent may go
on — lives in a chat. This sprint gives it a record, a state machine, a review
loop with nudges, a detection that suggests one, a gate for project runs, and a
way to share it on the ticket. Success: from a session panel or the studio a
person can create, review, approve and share a wireframe without typing into a
terminal, and an agent briefed to wait does wait.

## Refs re-verified at HEAD (2026-12-14)

- ✔ The studio lists `design/<screen>.png|.jsx` of the session's change as
  `okena_core::agent_studio::Wireframe` (`crates/okena-core/src/agent_studio.rs:52`,
  `wireframes_from_listing` `:70`), read by the daemon in `studio_facts_for`
  (`crates/okena-app-core/src/workspace/actions/execute/spec_work.rs:656`),
  answered by `ActionRequest::AgentStudio` (`crates/okena-core/src/api.rs:3665`,
  arm `crates/okena-daemon-core/src/command_loop.rs:3613`).
- ✔ A wireframe card is one per screen, magenta, click → lightbox
  (`agent_studio.rs:1047-1071`; lightbox `crates/okena-app/src/views/agent_studio/render.rs:944`);
  images come through `ReadPathFileBytes` (`api.rs:1942`,
  `views/agent_studio/mod.rs:499`).
- ✔ Per-session resources are stored on `AgentSessionState`
  (`crates/okena-core/src/harness.rs:355` `test_envs`), written by the daemon
  with `ws.notify_data(cx)` (`crates/okena-daemon-core/src/test_env.rs:457`),
  mirrored to clients in the snapshot.
- ✔ The daemon tells an agent through the self bridge with
  `agent_send_instruction`, text from a partial rendered by
  `automation_prompts::text` (`crates/okena-daemon-core/src/automations/loops.rs:658`,
  `automations/mod.rs:160`).
- ✔ `AgentStartInGroup` starts another agent in the session's directory on its
  task and change, nested under its group (`api.rs:3741`,
  `execute/tasks.rs:3713`).
- ✔ MCP tools are JSON definitions + one action each
  (`crates/okena-cli/src/mcp.rs:744` test-env tools, `:1106` dispatch); the
  tool list is pinned by a test (`mcp.rs:~2990`).
- ✔ `okena_report_spec` merges a partial `SpecLink` (`crates/okena-core/src/spec_work.rs:60`,
  `mcp.rs:1291`).
- ✔ The Linear provider has comments but no uploads or attachments
  (`crates/okena-tasks/src/providers/linear.rs:1247`); HTTP goes through
  `okena_transport::http` with a mock for tests (`crates/okena-transport/src/http.rs:624`),
  which has no raw-bytes body yet (`http.rs:152` takes a string).
- ✔ A project run plans starts in `okena_automations::project_run::plan`
  (`crates/okena-automations/src/project_run.rs:306`); `RunTicket` carries no
  labels (`crates/okena-core/src/project_run.rs:211`).
- ✔ An older daemon refuses a new action with serde's `unknown variant`
  (`crates/okena-app/src/views/agent_session/mod.rs:44`).
- ⚠ OpenPencil is driven by its MCP server only on the machine its desktop app
  runs on; okena cannot render a `.jsx` into it itself. Opening a `.pen` file
  in the app is a plain `open -b net.dannote.open-pencil <file>` on macOS.

## Data model and wire

`okena_core::wireframe` (new, GPUI-free, pure):

- `WireframeRecord { id, title, status, revision, screens, root, change,
  tasks, made_by, made_on, notes, feedback, shared, created_at, updated_at,
  discovered }`; `WireframeScreen { name, title, image, source, pen }` with
  paths relative to `root` (an absolute directory on the owning daemon).
- `WireframeStatus`: `draft → in_review → changes_requested → (revision+1)
  in_review → approved`; `approved → changes_requested` reopens.
  Transition table `WireframeStatus::after(event)`.
- `AgentSessionState::wireframes: Vec<WireframeRecord>` (`#[serde(default)]`),
  kept on the session that **waits** on the wireframe; `made_by` names the
  session that draws it when that is another one.
- `SpecLink::wireframe: Option<bool>` — the `/build` decision ("Wireframe? →
  yes"), reported with `okena_report_spec { wireframe: true }`.
- `ActionRequest` (appended): `WireframeRegister`, `WireframeStatus`,
  `WireframeReview`, `WireframeCreate`, `WireframeShare`, `WireframeOpen`.
  Every new field `#[serde(default)]`; the desktop shows `OLDER_DAEMON` when
  the session's daemon refuses one.
- Setting `wireframes.share_on_approve` (per machine, default off).

## MCP tools

- `okena_wireframe_register {title, screens:[{name, image?, source?, pen?, title?}],
  root?, change?, tasks?, id?, notes?, submit?=true}` — a new wireframe, or a
  new revision of `id`. Submitting puts it in review.
- `okena_wireframe_status {}` — the wireframes this session waits on or draws,
  with status, revision and the reviewer's feedback.

## Review flow

1. Agent registers → `in_review`; studio and panel show **Wireframe to review**
   (needs you, Review urgency).
2. **Approve** → `approved`; the drawing agent is told with
   `wireframe-approved`; the waiting session (when another) too, which may now
   implement; shared to Linear when `share_on_approve`.
3. **Request changes** (text, optionally `screen: note` lines) →
   `changes_requested`; the drawing agent is told with
   `wireframe-changes-requested`, carrying the feedback. Its next register is
   revision + 1, in review again.
4. **Open in OpenPencil**: a `.pen` is fetched from the owning daemon and
   opened in the app (macOS); else, with a `.jsx`, the drawing agent is asked
   to render it into the running app (`wireframe-open`); else the PNG opens in
   the system viewer.

## Detection

`wireframe::detect(signals)` scores: the spec's decision (decisive either
way), ticket labels (`frontend`, `ui`, `ux`, `design`, `web`, …), UI words in
ticket titles and the session goal, changed files under frontend paths
(`*.tsx`, `*.vue`, `frontend/`, `web/`, `apps/*/src/components`, …), and an
existing `design/` folder. `wireframe::offer` decides the button: **Create
wireframe** (suggested, with the reasons on hover) when detected and none
exists; a quiet **+ Wireframe** otherwise; nothing once one exists.

Entry points: the session panel's WIREFRAMES section, the studio's wireframe
lane (placeholder card button), the Change studio (same canvas). The task
detail and the spec card reach it through the studio. Clicking offers **Ask
this agent** (`wireframe-create` sent to the session) or **New wireframe
agent** (`AgentStartInGroup` briefed with `wireframe-create`, placeholder
record `made_by` the new session).

## Devbox

OpenPencil runs on the Mac; a devbox agent cannot draw. Default (Decision 2):
for a session on a remote daemon, **New wireframe agent** is offered as
"on this Mac" only when the Mac has a project with the same `origin`; the
desktop asks the session's daemon for the branch and change
(`WireframeCreate { mode: elsewhere }`, which records a placeholder "being
drawn on <Mac>"), then starts the agent on the local daemon in that project,
briefed with `wireframe-relay`: work in a worktree of the session's branch,
write `design/`, commit and push to the branch. Review happens on the Mac's
record; Approve on a relayed record also approves the devbox placeholder and
tells the devbox agent to pull. Limitation, documented: the devbox sees the
images only after the push and a pull; without a local clone of the repository
there is no wireframe agent for a devbox session.

## Spec and project-run gating

- `spec-build` brief: when the change wants a wireframe, report
  `wireframe: true`, create it (OpenPencil if its MCP is there) and register it
  **before** dispatching build tickets; dispatch once okena says it is approved.
- Task-start brief carries `{>wireframe-wait}` when the session's spec link
  says a wireframe is wanted: implement UI only after approval.
- Project runs: run-level gate (Decision 3). `ProjectRun::wireframe` is
  refreshed each minute from the sessions on the run's change; while
  `wanted && !approved`, `plan` starts no build ticket (they stay queued,
  reason "waiting on wireframe approval"); **Start now** on a ticket still
  overrides.

## Linear sharing

`TaskProvider::upload_file` (Linear: `fileUpload` + PUT) and
`TaskProvider::attach_link` (Linear: `attachmentCreate`). **Add to Linear** on
a card (and on approval when `share_on_approve`) uploads each PNG and comments
on each of the wireframe's tickets (record `tasks`, else the session's linked
tickets) with the images, title, revision, status and the change/branch; the
share is recorded so the card says "on ENG-123 · rev 2". Tests mock HTTP.

## Work units

### WU1 — Core types and pure logic (M)
- **Scope.** `okena_core::wireframe`: types, transitions, register/review
  application, discovery merge, detection, offer, gate, attention, Linear
  comment body. `AgentSessionState::wireframes`, `SpecLink::wireframe`.
- **Acceptance.** Unit tests for every transition, revision bump, detection
  signals, offer, gate.
- **Touch.** `crates/okena-core/src/{wireframe.rs,harness.rs,spec_work.rs,lib.rs}`.

### WU2 — Wire + daemon (M)
- **Scope.** Six actions; `okena-daemon-core/src/wireframe.rs` (register,
  status, review with nudges, create, open, share); exhaustive arms; remote id
  stripping; client timeouts.
- **Acceptance.** Daemon unit tests over a `Workspace`: register stores on the
  waiting session, review moves status and yields the right instructions.

### WU3 — Flows and MCP (S)
- **Scope.** `Flow::WireframeCreate`; partials `wireframe-approved`,
  `wireframe-changes-requested`, `wireframe-open`, `wireframe-wait`,
  `wireframe-relay`; spec-build and task-start text; the two MCP tools and
  `okena_report_spec.wireframe`.
- **Acceptance.** Render tests (complete, no unknown vars); MCP body tests and
  the pinned tool list.

### WU4 — Panel and studio (L)
- **Scope.** Panel WIREFRAMES section (status, revision, Approve, Review,
  Add to Linear, Create wireframe); studio wireframe cards per record with
  thumbnail, chip, revision, Approve / Request changes / Open in OpenPencil /
  Add to Linear, lightbox per screen; needs-you item; edges task/spec →
  wireframe → maker agent; project studio wireframe card on the run.
- **Acceptance.** `assemble` tests for cards, buttons, edges and needs-you;
  clippy clean.

### WU5 — Linear sharing (M)
- **Scope.** Raw-bytes HTTP body; provider upload + attachment; daemon share.
- **Acceptance.** Mocked Linear test: upload then PUT then comment with the
  asset URL.

### WU6 — Project-run gate (S)
- **Scope.** `ProjectRun::wireframe`, `plan` honours it, daemon refreshes it.
- **Acceptance.** `plan` test: gated run starts nothing, start_now overrides.

### WU7 — Devbox relay (M)
- **Scope.** As in *Devbox* above.
- **Acceptance.** Pure test for the relay decision (which machine, which
  project); manual on a devbox.

### WU8 — Docs (S)
- `docs/reference/wireframes.md` (new), agent-studio.md, specs.md,
  knowledge.md, automations.md; archive this sprint.

## Out of scope (explicit)

- Rendering a `.jsx` into OpenPencil without an agent (OpenPencil has no CLI).
- Saving `.pen` from the MCP (the app refuses paths outside its scope).
- Posting to a Linear **project** (project updates): tickets only.
- A web/mobile client UI for wireframes (the wire is there).

## Decisions

1. **Records live on the session that waits** (`made_by` names the drawer):
   the review lands where the implementing work is, and one lookup serves the
   panel, the studio and the gate. Rejected: a profile-wide store keyed by
   change — no owner to tell, and devbox sessions would split it.
2. **Devbox: draw on the Mac, push to the branch** (see *Devbox*). Rejected:
   okena copying files between daemons — a second file channel for one
   feature, and the branch is where the files must end up anyway.
3. **Project runs gate the whole run, not per ticket**: `RunTicket` has no
   labels, and `/build` decides "wireframe or not" per change. A ticket can
   still be started by hand.
4. **Discovered `design/` screens are a draft record** (`id change:<id>`),
   adopted into a real record on the first review action.
5. **Auto-share on approval is off by default** (`wireframes.share_on_approve`).

## Sequencing

WU1 → WU2 → (WU3 ‖ WU5 ‖ WU6) → WU4 → WU7 → WU8.

## Run log

<!-- Append as you work. -->

- The relay needs the repository's key on the request: `RelayRequest::repo`
  added (`github.com/owner/name` from `origin`), matched against this
  machine's clones.
- "Needs you" comes from the agent's own report (the brief and the
  `wireframe-wait` partial tell it to report `ready_for_review` / `blocked`),
  not a daemon-set state, so it never fights the agent's own report; the
  studio and project studio add their own needs-you card.
- Image keys changed from the screen name to `record/screen`, so two
  wireframes with a `login` screen do not share a thumbnail.
