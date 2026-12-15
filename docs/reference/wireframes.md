# Wireframes

A wireframe is a resource of an agent session: screens a person reviews
before the UI is built. Each screen is a PNG, with the `.jsx` component or
OpenPencil `.pen` document it was drawn from. A wireframe has a title, a
revision and a status:

```
draft ──submit──▶ in review ──approve──▶ approved
                     │  ▲
       request changes  │ register again (next revision)
                     ▼  │
               changes requested
```

The rules are pure, in `okena_core::wireframe`. The daemon applies them in
`okena-daemon-core/src/wireframe.rs`.

## Where a wireframe lives

A wireframe is kept on the session that waits on it
(`AgentSessionState::wireframes`, a `WireframeRecord` each). When that
session's own agent draws it, the record has no `made_by`. When another
agent draws it, `made_by` names that agent's session. In both cases it is
shown, reviewed and gated on the waiting session.

| Field | What |
|---|---|
| `id` | `wf-000001`, numbered on its session. A draft found on disk is `change:<id>` |
| `title`, `revision`, `status` | as above. Registering after a review of the current revision bumps `revision` |
| `screens` | `{name, title?, image?, source?, pen?}`. Paths are relative to `root`, or absolute |
| `root` | the folder the screens are in, on the session's machine |
| `change`, `tasks` | the OpenSpec change and the tickets it is for, filled from the session |
| `made_by`, `made_on`, `branch` | another session that draws it; another machine that draws it and the branch its screens come on |
| `relay` | on a wireframe drawn here for a session on another machine: that session's connection, id and wireframe |
| `feedback`, `shared` | each review (verdict, text, notes per screen, revision), each ticket it was posted on, per revision |
| `discovered` | a draft made from the change's `design/` folder |

A change's `openspec/changes/<id>/design/*.png` (from `/build`, or put there by
hand) that no wireframe covers is shown as a draft, `change:<id>`. The first
review adopts it: from then on it is a record in review like any other.

## What agents do (MCP)

| Tool | Does |
|---|---|
| `okena_wireframe_register` | Record or revise a wireframe: `title`, `root` (absolute), `change`, `screens`, and `id` to revise one. It goes in review unless `submit: false`. Sent by the agent that drew it: it lands on the session waiting on that agent (the one whose wireframe has `made_by` set to it), else on its own session. A second registration on the same change revises the open wireframe |
| `okena_wireframe_status` | Every wireframe the caller waits on or draws, with its feedback, and `may_build_ui` (false while one is not approved) |
| `okena_report_spec` | Takes `wireframe: true/false`: the change's own decision on whether it needs one |

## Review

Approve and Request changes are on the wireframe's studio card, in its large
view, in the session panel's **WIREFRAMES** section (Approve; **Review** opens
the studio) and in a task's detail. Request changes opens the studio's answer
box. A line `screen: …` there is a note on that screen. The rest is about the
whole wireframe.

`WireframeReview` records the verdict, then tells the agents through the
`wireframe-*` partials ([knowledge](knowledge.md#partials)):

| Verdict | Who is told | Partial |
|---|---|---|
| Request changes | the agent that drew it (`made_by`), else the session's own | `wireframe-changes-requested` |
| Approve | the agent that drew it | `wireframe-approved-maker` |
| Approve | the waiting session | `wireframe-approved`, with `wireframe-pull` when the screens are on another machine's branch |

A wireframe in review is a needs-you card in the studio and the project
studio. The agent waiting on it reports `ready_for_review` (when it drew the
wireframe) or `blocked` with status `waiting on wireframe review`, as the
`wireframe-create` brief and the `wireframe-wait` partial tell it. The agent
lists and the home view then show the session under what needs you.

## Create wireframe

`okena_core::wireframe::detect` reads these signals:

| Signal | Weight |
|---|---|
| The change's decision (`SpecLink::wireframe`) | decides alone |
| A ticket label such as `frontend`, `ui`, `design`, `web`, `mobile` | 3 |
| A UI word in a ticket title, the session's subject or its status | 2 |
| UI files changed (`.tsx`, `.jsx`, `.vue`, `.svelte`, `.css`, `.scss`, `.html`, or under `frontend/`, `web/`, `client/`, `ui/`, `src/components/`, `src/pages/`, `src/views/`) | 2 |
| Screens already in the change's `design/` folder | 3 |

A score of 3 or more is a suggestion. The studio also counts the files the
session changed, which `AgentStudio` reads: uncommitted, and on the branch
since the default branch. The panel and the task detail have no file list.

`offer` decides what is shown:

- With a wireframe, its card.
- With a suggestion, a **Wireframe suggested** card with the reasons.
- Otherwise, a quiet manual offer.

Each offer is in the studio, the session panel and a task's detail. A closed
session gets nothing.

| Button | `WireframeCreate` mode | Does |
|---|---|---|
| Ask this agent | `agent` | The session's own agent gets the `wireframe-create` brief. Refused when it is not running |
| New wireframe agent | `new_agent` | `AgentStartInGroup` with the brief as its goal. The new session draws it, and the waiting session is told with `wireframe-wait` |
| Draw on this desktop | `elsewhere` | Only for a session on another machine (see below) |

The `wireframe-create` brief has the agent take these steps:

1. Draw with the OpenPencil MCP (`openpencil`) when it is there, building
   from the repository's UI kit. Otherwise write each screen as a
   self-contained `.jsx`, with a PNG when it can render one.
2. Save the screens in `{design_dir}`: the change's `design/` folder, else
   `design/`.
3. Register the wireframe and wait.

## Devbox

OpenPencil is a desktop app, so a session on a devbox cannot draw with it.
**Draw on this desktop** takes these steps:

1. The desktop sends `WireframeCreate { mode: elsewhere }` to the devbox. Its
   daemon records the wireframe there with `made_on` and the session's
   `branch`, tells its agent to wait, and answers with the branch, the
   repository (`github.com/owner/name` from `origin`), the change, the design
   folder, the tickets and the agent the session runs.
2. The desktop sends `WireframeCreate { relay }` to its own daemon. That daemon
   finds its clone of the repository by its `origin` and starts a session
   there with the `wireframe-create` brief, running the devbox session's
   agent (else this machine's default agent). The `wireframe-relay` partial has
   the session check out the branch, draw, commit the screens and push. The
   local wireframe points back with `relay`.
3. The person reviews the local wireframe. When it is approved, the desktop
   also approves the devbox one, and its agent is told to pull the branch
   (`wireframe-pull`).

With no clone of the repository on the desktop, or no agent to run (the
session names none and no default agent is set here), step 2 refuses with a
message. The devbox's wireframe can also be approved directly from its card,
which carries Approve while `made_on` is set.

## Open in OpenPencil

- A screen with a `.pen`: the desktop fetches it from the session's machine
  (`ReadPathFileBytes`), writes it to a temporary folder and opens it with
  `open -b net.dannote.open-pencil` (macOS; `xdg-open` and `start`
  elsewhere).
- A screen with only a `.jsx`: `WireframeOpen` asks the agent that drew it to
  render the component in OpenPencil (`wireframe-open`).

## Spec work and project runs

`/build`, the `spec-build` brief, reports the change's decision with
`okena_report_spec { wireframe }`. When the change wants a wireframe, the
brief has the agent draw it before dispatching any agent, and wait until it is
approved.

A [project run](automations.md#project-runs) on a change holds its build
tickets while a wireframe of the change is not approved. This holds when the
change's link says it wants one, or when `ProjectRunSpec::wireframe` is set.
The daemon checks each minute (`change_gate`), puts the reason on the run
(`ProjectRun::wireframe_gate`, shown on the project studio's run card and as
an event), and starts no queued ticket while it is set. **Start now** on a
ticket still starts it.

## Share to Linear

**Add to Linear** (`WireframeShare`) runs on the session's machine, with that
machine's Linear connection:

1. Upload each PNG (`fileUpload`, then a PUT to the signed URL).
2. Comment on each of the wireframe's tickets with the status, the revision,
   the open feedback, the images and a link back to the okena session.

A ticket that already has the current revision is skipped. Setting
`wireframes.share_on_approve` (`settings.json`, off by default) shares on
every approval.

## Wire

`ActionRequest` variants (appended at the end): `WireframeRegister`,
`WireframeStatus`, `WireframeReview`, `WireframeCreate`, `WireframeShare`,
`WireframeOpen`. A desktop talking to an older daemon gets its refusal as
"This machine runs an older okena…". The fields added to `SpecLink`,
`AgentSessionState`, `ProjectRunSpec` and `ProjectRun` are
`#[serde(default)]`.
