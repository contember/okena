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
  on it; **← Back** returns.

The studio covers the window's main area (the grid, a harness view or an
extension page) until closed with **Close** or Esc. The sidebar stays. Opening
a session's terminal or a project from a card closes the studio and focuses it.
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
change (dashed), agent → task → spec → wireframes (agent → spec without a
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
| Worktree | each checkout, its repository and branch | focuses it; **Diff** opens what changed |
| Task | each ticket: key, title, provider state, labels | opens the ticket |
| Spec change | title, change id, phase, ticked/total as a bar, each task group with its ticket, ticket state and ticks (this agent's group highlighted), the Verify ticket | a group's row opens its ticket; **Linear project** |
| Wireframe | `design/<screen>.png` as a thumbnail, and whether a `.jsx` is beside it | opens the image large (click or Esc closes) |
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

## Where the data comes from

The graph is built on the client by `okena_core::agent_studio::assemble` from:

- the workspace mirror — the session as the panel reads it
  (`AgentSessionInfo`: activity, report, question, suggestions, assets with
  PR readiness and CI, worktrees, tickets' parent and children, loop), its
  `verification_runs`, `AgentSessionState::test_envs`, `started_by`, the
  sessions on the same change, and the services of its checkouts;
- `ActionRequest::AgentStudio { project_id }` — the change's status (as
  `SpecChangeStatus`) and the wireframes in the change's `design/` folder,
  read by the daemon that owns the session, off its workspace lock. Wireframes
  are listed only when the change was found as a directory; a change that
  exists only on `origin/spec/<id>` has none;
- `TaskGetMany` — the session's tickets and the change's tickets, at most
  once a minute;
- `ReadPathFileBytes` — each wireframe image, once per size and modification
  time.

Everything goes through the client of the daemon that owns the session, so a
devbox session's studio reads the devbox. It is read every 3 s while open.
`okena_core::agent_studio::layout` places the cards.
