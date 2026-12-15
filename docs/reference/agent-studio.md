# Agent studio

A canvas centred on one agent session, with every entity related to it as a
card: the agents around it, its project and worktrees, its task, its OpenSpec
change and wireframes, its pull requests with CI and the PR loop, its
verification run, its test environments, its resources, and what needs you.
Edges show how they hang together. Every card acts on a click. Desktop only.

## Opening it

- **From a session:** **Open studio** in the ⋯ menu on the session panel (the
  column's info panel and the Agents overview lanes), its network icon beside
  the menu while it is pinned there (it is by default), or `Cmd+Alt+O` /
  `Ctrl+Alt+O` for the focused session.
- **From a change:** **Change studio** in the panel's SPEC section. The studio
  centres on the session that drives the change — the one on it with no task
  group or ticket of its own, i.e. the agent that shaped it — else on the
  session it was opened from. Every agent on the change is a card either way.
- **Moving between sessions:** **Studio** on another agent's card re-centres
  on it; **← Back** returns. Selecting another agent session in the sidebar
  re-centres the open studio on that session too, and **← Back** returns from
  that as well. Selecting a project that is not an agent session closes the
  studio and shows the project.

The studio covers the window's main area (the grid, a harness view or an
extension page) until closed with **Close** or Esc. The sidebar stays. Closing
focuses the session the studio was showing; closing a project studio
leaves you where it was opened. Opening a session's terminal or a
project from a card closes the studio and focuses that one instead.
A card does what clicking it says; it carries no button that repeats its own
click (no **Open terminal** or **Open PR**), only buttons for other actions.

## The lanes

Cards are placed automatically in lanes around the agent:

| Lane | Cards |
|---|---|
| far left | spec change, wireframes |
| left | task, project, worktrees |
| centre | **needs you** (above the agent, most urgent nearest), the **agent**, then sub-agents and the other agents on the change (below) |
| right | pull requests still in play, **Earlier PRs**, test environments, resources |
| far right | CI checks, the PR loop, tests |

Every lane but the agent's has a small muted header naming the kinds in it.

Drag a card to place it; **Auto layout** hands every card back and fits.
Drag the background or scroll to pan, ⌘-scroll (Ctrl-scroll) to zoom around
the pointer. Cards and fonts are sized to read at 100 %. **Fit** (and the
first view) shows everything at up to 100 %, but never zooms out past 70 %:
when the studio is bigger than the window at 70 %, it centres on the agent
and what needs you instead, their top in sight. Zoomed out below 50 %, a card
shows only its title. Titles and lines end in an ellipsis; a two-line row in
two lines. Positions are kept while the studio is open, and reset when it
moves to another session.

Edges: agent → sub-agents (a parent → agent), agent → other agents on the
change (dashed), agent → task → spec → wireframes → the agent drawing one (agent → spec without a
task), agent → project → worktrees, agent → PR → CI, PR → loop, PR → tests
(agent → … without a PR), agent → Earlier PRs, agent → test environments,
agent → resources, and from whatever needs you to its card above the agent,
in its urgency colour.

Edges are bundled per lane (`okena_core::agent_studio::routes`): two or more
edges from one card into another lane share one trunk from the card to a
spine beside the lane, then a short branch with an arrow to each card.
Several cards stacked below their source (sub-agents under the agent) are
joined card to card down the stack. Edges from what needs you are never
bundled: each keeps its own thicker curve in its urgency colour.

## The cards

Every card has a kind (the small word over its title), a state chip and a
coloured edge on its left for the state: blue under way, green good, amber
waiting on someone, red failed, magenta notable, grey idle.

| Card | Shows | Click |
|---|---|---|
| Agent | the hero: a wider card with a larger title. Name, what it works on, state chip (`working`, `waiting · 3m`, `needs input`, …), what it is doing in words with how long it has been idle, agent command and model (`--model` from its launch), branch — with `pushed · no PR`, `local only · no PR` or `N not pushed · no PR` when the branch has no PR yet —, uncommitted changes, tokens and cost, its last status message | focuses its terminal; the branch row opens the branch |
| Sub-agent | sessions it started (`started_by`), the agents on its sub-tickets, and the agent that started it | focuses that session; **Studio** re-centres |
| Agent on the change | the other open sessions on the same OpenSpec change, with their ticket and group | same |
| Project | the repository the work is in | focuses the project |
| Worktrees | **Worktrees (N)**: every checkout the work is in, one dense line each — see [Worktrees](#worktrees) | a line focuses its checkout; the card opens or shuts the list when some are folded, or focuses its only one |
| Task | each ticket: key, title, provider state, labels | opens the ticket |
| Spec change | title, change id, phase, ticked/total as a bar, each task group with its ticket, ticket state and ticks (this agent's group highlighted), the Verify ticket | a group's row opens its ticket; **Linear project** |
| Wireframe | each [wireframe](wireframes.md) the session waits on or draws, and the change's `design/` screens no wireframe covers as a draft: the first screen as a thumbnail, a status chip (`draft`, `in review`, `changes requested`, `approved`), the revision, each screen with its files, the open feedback, the tickets it was posted on. **Approve**, **Request changes** (the answer box; a `screen: …` line is a note on that screen), **Open in OpenPencil**, **Add to Linear**. One in review is also a needs-you card. With none: **Wireframe suggested** with its reasons when the work reads as UI, else a faded card, both with **Ask this agent** and **New wireframe agent** (and **Draw on this desktop** for a session on another machine) | opens the screen large: the large view pages through the wireframe's screens and carries Approve, Request changes and Open in OpenPencil (click elsewhere or Esc closes) |
| Pull request | number and title, state, merge state, review decision, unresolved threads, merge queue, uncommitted changes. Only open and draft PRs, and the PR of the branch the agent is on whatever its state, get this card | opens the PR |
| Earlier PRs | one card for everything else: merged and closed PRs and branches with no PR the agent is no longer on, as `3 merged · 9 closed · 1 branch`. **Show the list** opens it in place into a dense list, one line each — number, title, a state chip — newest first, up to 24; **Hide the list** shuts it. Titled **Other branches** when it holds no PR | the card opens or shuts the list; a line opens its PR or branch |
| CI | passed/total as a bar, each check, failing first | a check opens its run |
| Loop | goal, phase, who it waits on, nudges, what it last did | opens its PR |
| Tests | the newest verification run: verdict or state, finished/total steps, each step's state | a step with a URL opens it; the card focuses the terminal |
| Test environment | dev server or preview, its checkout and backend, state, every URL | opens the first URL; each URL row opens that URL |
| Resources | what the agent registered over `okena_register_asset` (other than PRs and branches), and the services of the session and its checkouts with their ports | a registered link opens it |

Which PRs get a card is one pure rule, `okena_core::agent_studio::pr_place`:
a card for open and draft PRs and for the current branch's PR; a line on
**Earlier PRs** for every other PR and for a branch with no PR that is not
the current one; a line on the agent card for the current branch with no PR.
A PR seen twice (two checkouts, or detected and registered) is one card or
line. CI is shown only for PRs with a card.

A kind with nothing to show is greyed out in the legend, and says on hover
what would appear. **Show empty** in the legend adds a faded card for each
saying the same; it is off by default, and the window remembers the choice
for the next studio it opens (until the app restarts). Clicking a kind in the
legend hides or shows its cards. The agent and **Needs you** always show.

## Worktrees

A session that has worked a while has many checkouts, so they are not a card
each: they are one **Worktrees (N)** card (one per repository when they span
several, each titled the same with its repository as subtitle), built by
`okena_core::studio_worktrees`. N counts the worktrees not hidden.

- **A line** per worktree: its branch (or name), then quieter on the right
  its repository when one card mixes them, whose it is in the project studio
  (the ticket key, or `QA`), its branch's PR as `#42 open` / `merged` /
  `closed` / `draft` when the mirror's git status has it, `●` for uncommitted
  changes, `↑2` for unpushed commits, and how long since it was last active
  (`now`, `5m`, `3h`, `2d`, `6w`, from the checkout's last activity). Its dot
  takes the PR's colour, else amber with uncommitted changes. Clicking a line
  focuses that checkout; **Diff** and **Hide** appear at the end of the line
  on hover.
- **Order:** most recently active first; never-active last, then by name.
- **Fold:** the 4 most recent show; the rest fold behind an **N older** line.
  It (and the card's click) opens the card in place into the full list, up to
  16 lines and a `+N more`, with **Show fewer** to shut it. Open cards are
  kept like **Earlier PRs**: while the studio stays on the same centre.
- **Hide:** **Hide** on a line hides that worktree; **Hide older** on the card
  hides all but the 4 most recent. Hidden ones leave the list and are counted
  in the subtitle and on an **N hidden · show** line, which shows them all
  again. Hiding only takes them off this studio: nothing is removed.
- **Where hidden is kept:** per window and per studio centre — the session's
  project id, or `project:<provider>:<group>` for a project studio — in the
  window's `studio_hidden_worktrees`, saved with the rest of the window's
  presentation in `window-layout.json` (client-owned; the daemon never sees
  it). It survives a restart.

Edges point at the card, not its lines: project → Worktrees (agent →
Worktrees with no project) in the agent studio, repository → Worktrees in the
project studio. In the project studio the card holds the checkouts of the
run's workers and sits in the repository's column, under it; worker →
worktree edges are not drawn, each line names its ticket instead.

## Needs you

What needs a person is a red, amber or magenta card above the agent, with a
breathing ring, and the card it comes from rings too. Most urgent first:

1. **Blocking** — the agent waits on a permission prompt (the card opens
   its terminal to approve it: okena never answers a prompt for you), asks a question
   (**Answer** opens a box at the bottom; Enter sends it to the agent as the
   panel's instruction does; the agent's suggestions are buttons), or is
   blocked; a sub-agent or agent on the change needs input or is blocked; a
   change ticket is labelled `needs-you`, or an agent on the change waits.
2. **Failing** — a change ticket is labelled `failed`; the PR conflicts or has
   changes requested while no PR loop runs; the loop gave up; the newest
   verification run failed; a test environment failed.
3. **Your turn** — the agent or another is ready for review; the change is
   ready to test (with its Verify ticket) or to archive.

The toolbar counts them.

## Project studio

The same canvas centred on a Linear project and its [project
run](automations.md#project-runs), built by `okena_core::project_studio`.

- **Opening it:** **Open the project studio** in the RUN section of a project
  in the Tasks view, or the network icon on a task's detail, which opens the
  studio of the task's project. The studio reads the machine the run is on.
- **The run** is in the middle: status, progress, its lead (the session its
  workers are nested under, with what it is doing; a click shows it), workers
  busy against the cap, the goal, QA's round, the notes and the last events.
  Its buttons are **Pause** / **Resume**, **Lead** (while the lead is open),
  **Stop**, **−** / **+** workers and **Note**. A note
  is typed in the box at the bottom and every worker started after it is
  told. The card opens the project in Linear. To its left is the repository
  the run works in, and under it the workers' checkouts as one
  [Worktrees](#worktrees) card.
- **Tickets** stand in bands left to right by how deep they sit in the
  blocked-by graph (what nothing blocks first), then the fixes QA asked for,
  then QA. Each ticket is a chain read across:
  - **The ticket:** the run's phase, its state in Linear, what it still waits
    on and why it failed. The card opens the ticket. Buttons: **Retry** /
    **Skip** when it failed, **Start now** / **Skip** while it waits,
    **Message** while it works.
  - **The worker on it:** activity and report. The card opens its terminal.
    Buttons: **Studio** (re-centres on it; **← Back** returns), **Message**.
  - **Its PR:** the loop's phase, the branch, CI and failing checks.
- **QA** is the Verify ticket's chain. Its worker's newest verification run
  is the **QA plan** card, with each step's result. Its test environment has
  a card with its URLs.
- **Edges:** blocked-by (green once the blocker is done), ticket → worker →
  PR, the run to the first band, and every last build ticket to the Verify
  ticket, since QA waits for all of them. A fix hangs off the Verify ticket.
- **Needs you**, above the run: a worker asking a question (**Answer** sends
  the reply through the run's `message` control) or blocked, a failed ticket
  (**Retry** / **Skip**), QA stopped or given up (**Retry QA**), a failed test
  environment, and the run's last error.

With no run the studio shows the project's tickets with their Linear state
only, read with `task_group_detail`, and nothing to steer. A finished run
keeps its cards; only **Resume** is offered. The studio reads
`project_run_status` every few seconds while open. Sessions come from the
workspace mirror, as in the agent studio. A daemon without project runs says
so on the toolbar.

## Where the data comes from

The graph is built on the client by `okena_core::agent_studio::assemble` from:

- the workspace mirror — the session as the panel reads it
  (`AgentSessionInfo`: activity, report, question, suggestions, assets with
  PR readiness and CI, worktrees, tickets' parent and children, loop), its
  `verification_runs`, `AgentSessionState::test_envs`, `started_by`, the
  sessions on the same change, the services of its checkouts, and each
  checkout's last activity and git status (uncommitted lines, unpushed
  commits, its PR);
- `ActionRequest::AgentStudio { project_id }` — the change's status (as
  `SpecChangeStatus`) and the wireframes in the change's `design/` folder,
  read by the daemon that owns the session, off its workspace lock. Wireframes
  are listed only when the change was found as a directory; a change that
  exists only on `origin/spec/<id>` has none;
- `TaskGetMany` — the session's tickets and the change's tickets, at most
  once a minute;
- `ReadPathFileBytes` — each wireframe image, once per size and modification
  time (a registered screen: once per revision and update);
- `AgentSessionState::wireframes` from the mirror, and `StudioFacts::changed`
  (the files the session changed, for [detection](wireframes.md#create-wireframe)).

Everything goes through the client of the daemon that owns the session, so a
devbox session's studio reads the devbox. It is read every 3 s while open.
`okena_core::agent_studio::layout` places the cards.
