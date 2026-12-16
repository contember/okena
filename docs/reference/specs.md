# Specs (OpenSpec)

A **spec origin** is an OpenSpec root: a folder holding an `openspec/` tree of
capabilities and changes ([OpenSpec](https://github.com/Fission-AI/OpenSpec)).
Spec origins are one of the three origin types of the
[Library](library.md), listed there under **Specs**.

The format belongs to OpenSpec. okena reads and writes the files the `openspec`
CLI does, in the shapes it does, so okena and the CLI work on one machine's
stores side by side: a store okena registers is listed by `openspec store
list`, and a store the CLI registers is listed in the Library. The CLI does not
need to be installed.

## Layout

```text
<root>/
├── .openspec-store/store.yaml    a store's identity (stores only)
└── openspec/
    ├── config.yaml               schema, `store:` pointer, `references:`
    ├── specs/**/spec.md          one capability per directory holding a spec.md
    └── changes/
        ├── <change>/             an active change
        │   ├── .openspec.yaml    change metadata
        │   └── proposal.md, …    its artifacts
        └── archive/<change>/     a completed change
```

What counts, following the CLI's discovery rules:

- **Capability:** any `spec.md` under `openspec/specs/`, one folder deep or
  more. Its id is the directory path, so `specs/platform/session/spec.md` is
  `platform/session`.
- **Change:** any directory under `openspec/changes/` other than `archive`,
  even one holding only `.openspec.yaml`, which is what `openspec new change`
  scaffolds. A change with no artifacts is listed with "no artifacts yet".
- **Archived change:** a directory under `openspec/changes/archive/`.
- **Skipped:** names starting with a dot, and symlinked directories. A
  symlinked `spec.md` counts only when it resolves inside the specs folder or
  its own capability directory.

## Discovery

okena follows OpenSpec's store model
([openspec.dev/docs/stores](https://openspec.dev/docs/stores)) and finds spec
origins in three places, deduplicated by resolved path:

| Kind | Found in | Library key |
|---|---|---|
| `store` | OpenSpec's machine registry, `<data>/stores/registry.yaml`: what `openspec store list` shows | `spec:store:<id>` |
| `project` | A project of the space whose repository holds an `openspec/` tree | `spec:path:<absolute path>` |
| `folder` | `spaces[].library.spec.folders` | `spec:path:<absolute path>` |

- **Pointers:** a project whose `openspec/config.yaml` only says `store: <id>`
  resolves to that store, as the CLI does. It adds the project to the store's
  "used by" list and no origin of its own.
- **References:** each root's `references:` are resolved against the registry
  and listed on the origin.
- **Worktrees and agent sessions** are never searched.
- **Problems** are reported on the origin with OpenSpec's own diagnostic codes,
  so they read the same as what `openspec doctor` says. One broken store never
  hides the others.

Listing registered stores and searching projects can each be switched off per
space ([configuration.md](configuration.md#library)). With the registry
listing off, a store is still shown when a project points at it.

## Stores

A store is a root registered on the machine under an id, which
`--store <id>` selects in the CLI. The Library adds and removes them through
OpenSpec's own files:

| In the Library | Same as |
|---|---|
| **Clone a repository** | `git clone`, then `openspec store register <path>` |
| **Add an existing folder** | `openspec store register <path> [--id <id>]` |
| **Create a new store** | `openspec store setup <id> --path <path> [--remote <url>]`, with or without `--init-git` |
| **Remove** on a store | `openspec store unregister <id>` |
| **Make default** / **Clear default** | `openspec config set defaultStore <id>` / `openspec config unset defaultStore` |

The rules are the CLI's:

- **Registry lock:** every change to `registry.yaml` takes the CLI's
  `registry.yaml.lock`, so okena and a running `openspec` never write over each
  other.
- **One-to-one:** a store id has one checkout, and a checkout has one id.
- **Identity:** a store's id comes from `.openspec-store/store.yaml`.
  Registering a root that has none writes one; commit it so every clone carries
  the same id.
- **Create** refuses a file, a non-empty folder that is not a root, and a
  folder inside another git repository. It makes one initial commit, and if a
  step fails before that commit everything it created is removed.
- **Clone:** with no destination, the clone goes into
  `spaces[].library.spec.clone_dir` (default `~/openspec`), in the folder
  `git clone` would name. A repository that turns out not to be an OpenSpec
  root stays on disk, and the error says where it is.
- **Remove** takes the store out of the registry and leaves the checkout on
  disk. Removing a `folder` origin drops it from
  `spaces[].library.spec.folders` instead. A `project` origin has no Remove.

The store marked **machine default** is OpenSpec's `defaultStore`, read from
`<config>/config.json`. A `defaultStore` naming a store that is not registered
is reported as a problem.

The data and config directories resolve as the CLI resolves them:
`$XDG_DATA_HOME/openspec`, else `~/.local/share/openspec`
(`%LOCALAPPDATA%\openspec` on Windows), and `$XDG_CONFIG_HOME/openspec`, else
`~/.config/openspec` (`%APPDATA%\openspec` on Windows). Both can be set per
space.

## In the Library

Opening a spec origin shows its tree: **Changes**, then **Specs**, then the
archive. The page around it (search, editing, the origin overview with git, the
Origins page) is the same for every origin type and is described in
[library.md](library.md#the-library-page).

- **Files:** `+` creates a change folder, a capability
  (`openspec/specs/<name>/spec.md`) or a document inside a change. The open
  document has **Rename** and **Delete…**. Deleting a change's last document
  leaves the change listed.
- **New change** writes the `.openspec.yaml` that `openspec new change` writes,
  plus a stub `proposal.md` holding the idea, then starts an agent in the root
  to fill the change in. An existing change of that name is never overwritten.
  When the root is a store, the agent is told to pass `--store <id>` to the
  CLI; a folder or project root is reached from its own directory.
- **Refine with agent** starts an agent on the open document.
- **CLI hint:** the overview shows how to reach the origin from a terminal:
  `openspec list --store <id>` for a store, `cd <path> && openspec list`
  otherwise.
- **Launch context:** spec documents and active change folders are offered in
  every launcher's [context search](knowledge.md#launch-context).

Spec origins are not layered: they have no order, and nothing in one overrides
anything in another.

## Limits

Reading and writing are confined to discovered origins. A key the daemon did
not discover is refused, and so is a path that resolves outside its origin.

## Spec work

A repository can carry its own OpenSpec process as agent skills. Take a
repository whose `.claude/skills/idea/SKILL.md` files an idea as a Backlog
bullet, and whose `.claude/skills/build/SKILL.md` interviews, writes
`openspec/changes/<id>/` on a `spec/<id>` branch, creates a Linear project
with one ticket per task group (`## N.` in `tasks.md`) plus a Verify ticket,
and dispatches an agent per ticket. Linear owns status, owner and
dates; `openspec/` owns why and what. okena starts that process, hands it its
sources, and shows where each change stands on the agents working on it.

### Starting a change from a task

**Tasks → New** has a **Ticket / OpenSpec change** switch. As a change, the form
asks for:

- **Repository:** a healthy spec origin; a project's own root is listed first.
- **Type:** `feature`, `bug`, `refactor`, `infra`, or left to the agent.
- **Sources:** links one per line, or pasted text. Each line that is a URL on
  its own is a link, told apart by host (Granola, Slack, Notion, Linear, GitHub,
  other); every run of other lines is one pasted note.

**Start the spec** sends `spec_build_start`. The agent runs in the root, briefed
by the [`spec-build`](knowledge.md#flows) flow:

| The root has | The brief says |
|---|---|
| `.claude/skills/build/SKILL.md` | Run `/build` with the idea and sources and follow the skill, running OpenSpec as it says (`scripts/openspec.sh` when the repository pins the CLI there). The skill dispatches with okena's intake labels (`okena:build`, `okena:build-n-merge`); the brief has the agent check the intake with `--dry-run` and say when a trigger is missing. |
| no `/build` | Interview, `openspec new change`, write the artifacts from `openspec instructions`, split `tasks.md` into independent groups, validate, then file one task per group with okena's task tools and start an agent per group. |

okena calls no Slack, Notion, Granola or Linear API for the sources. The brief
lists each link with the connector to read it with, and quotes pasted notes
(cut at 16 000 characters, saying so). It also says that in the change and the
tickets a source is a link in the proposal's `## Source` section, never quoted
content. okena does not scaffold the change: the process picks its id.

Each agent the process dispatches, by an intake label or `okena_start_work`,
[claims its ticket](automations.md#ticket-claims) as it starts, so a ticket
already worked on, here or on another machine, is not started twice.

### The link

A session's change is agent-reported state on the session
(`AgentSessionState::spec`): the root, the change id, a working title, the
group and ticket it builds, the Linear project, the Verify ticket, and a phase
(`shaping`, `building`, `testing`, `done`).

| Set by | When |
|---|---|
| `spec_build_start` | At start: the root, the title, phase `shaping`. |
| Starting work on a ticket | The ticket's description names the change (``Part of OpenSpec change `<id>` `` or `openspec/changes/<id>/`, as `/build`'s agent brief does): the change, the ticket, phase `building`. |
| `okena_report_spec` (MCP) | The agent, whenever it learns something: only the fields given change, an empty string clears one. `wireframe: true/false` is the change's decision on whether a person sees a [wireframe](wireframes.md) before the UI is built; `/build` reports it, and a project run on a change that wants one holds its build tickets until one is approved. |
| A Library **New change** | The scaffolded change (`spec_change`). |

A session with no link of its own is on the change of the session that started
it (`started_by`, up the chain), without its parent's group and ticket.
`okena_list_sessions` carries each session's link, so the orchestrator sees
which change each agent is on.

A session nobody linked is linked by **detection** (next section), or by the
person from its panel. `SpecLink::source` records how ("branch spec/add-login",
"ticket ENG-5053", "detected by an agent", "you") and the panel shows it.

### Detection

When a session's panel shows and the session has no link and nothing has looked
yet (`spec_detect::should_detect`), the client posts `spec_detect`. The daemon
marks the session `running` (the panel says "Detecting…"), then, off its loop
and workspace lock:

1. **First pass, deterministic** (`okena_core::spec_detect::detect`), first
   match wins:
   1. a branch `spec/<id>` (the session's checkouts, pushed branches, PR
      branches);
   2. a worktree path `…/worktrees/spec-<id>`;
   3. the session's goal naming a change;
   4. a linked task whose Linear ticket belongs to a change;
   5. a ticket key in a branch name (`eng-5053-…` → `ENG-5053`) whose ticket
      belongs to one;
   6. files touched under `openspec/changes/<id>/` (most files wins, archive
      skipped);
   7. a PR's title or body naming a change, then a ticket of one;
   8. failing all, the first ticket found that has a Linear project: linked to
      the ticket and project, with no change.

   A ticket "belongs to" a change when its description has ``Part of OpenSpec
   change `<id>` `` (or `openspec/changes/<id>/`), or a ticket in its Linear
   project does. Each key is looked up once. A match is linked at once, with
   **Undo**.
2. **Classifier**, only when the first pass found nothing, once per session on
   its own and again on **Detect**: the `spec-detect` flow rendered with the
   session's goal, branches, touched files, PR text, the last 150 lines of its
   agent's screen, the open changes okena knows (on disk and
   `origin/spec/*`) and the person's open Linear tickets, run headless as
   `claude -p --model haiku` (two-minute cap) in the session's directory. It
   never types into the session. Its JSON answer (`spec_detect::verdict`):
   confidence ≥ 0.8 links automatically with Undo; ≥ 0.45 is a suggestion
   ("Looks like change X — Link / Dismiss"); lower is nothing. A change id not
   among the known changes is at most a suggestion.

A guess never replaces a link the agent or the person made. What detection did
is kept on the session as `AgentSessionState::spec_detect` (`running`,
`linked`, `suggested`, `not_found`, `dismissed`, `failed`). Undo turns the link
back into a suggestion; unlinking or dismissing stops detection from running
again on its own.

### Linking by hand, and making tracked work of a session

The actions below are the placeholder's primary button and text links, or
entries in the section's ⋯ menu (see [On the session panel](#on-the-session-panel)).

| Action | What it does |
|---|---|
| **Link existing…** | `spec_candidates`: open changes in the session's roots and every root another session's spec names, and the person's open Linear tickets by project. Picking a ticket links its ticket, project and, when known, change (`spec_link_set` completes a ticket-only link from Linear). |
| **Create spec from this session** | `spec_from_session` with `mode: spec`: a new session on the `session-to-spec` flow in the OpenSpec root (the session's checkouts first, then other sessions' spec roots), briefed with the session's branches, commits, PRs and tickets and the repository's own process (`/build` or the CLI). It writes the change after the fact (done work as a group, the rest as groups), creates the Linear project and tickets with merged work filed Done and its PRs attached, and links the original session with `okena_report_spec` and `session`. |
| **Make this a task** | `spec_from_session` with `mode: task`: the `session-to-task` flow drafts one Linear ticket from the work, files it with its PRs, sets it Done or In Review, links the session, and offers a project and spec. |
| **Detect** | `spec_detect` with `again`: both passes again. |

`okena_report_spec` takes an optional `session` (another session's id), which is
how those agents link the session they were started for.

### Where else a change shows

- **Sidebar agent cards** carry a `spec <id>` chip next to the ticket chip.
- **Tasks view rows** carry the task's change and the agents on it (`3 agents ·
  1 waiting`, names in the tooltip): from the task's own brief, else a session
  linked to that ticket, else a session linked to its Linear project
  (`task_change`).
- **Agents on this change** on the panel lists every open session whose link,
  automatic or not, or whose starter's link, is on the change.
- **Tasks view project headings** carry the project's change as a chip
  (`spec <id> · 3/7 · 2 agents`, amber when an agent waits on you); a click
  opens the change. The chevron folds the project; the rest of the heading
  selects it.

### A Linear project in the Tasks view

The list heads a project when a task of yours is in it, and also when you
lead it or are one of its members, whether or not any of its issues are
assigned to you. Those projects are read beside your tasks on every refresh
(`TaskMemberGroups`, one Linear `projects` query filtered on
`lead.isMe` or `members.some.isMe`, completed and cancelled ones left out)
and carry a **Lead** or **Member** chip; a project with only your tasks has
none. One with none of your tasks gets an empty heading under **Tasks**
(not repeated when it is already headed under Active), after the projects
that hold tasks and before "No project": started first, then planned,
backlog and paused, most recently updated first inside each
(`sort_member_groups`). The heading selects, specs and runs the project
like any other, and **Mine** / **Everyone's** loads its open issues.

The space's scope narrows them on the daemon and the filter bar in the view
(`group_selection_admits`): a project passes a selection on projects by its
id, one on teams by its teams, and the search by its name. A selection of
labels, statuses, milestones or iterations hides them, since those describe
tasks and an empty project has none to match. A provider without the notion
(Azure DevOps) answers no projects (`TaskProvider::list_member_groups`
defaults to empty); a daemon that predates `TaskMemberGroups` leaves the list
as only the projects your tasks bring.

Selecting a project's heading shows the project in the detail pane, in place
of a task:

- **Where it stands:** its status, progress (with a bar), lead, start and
  target dates, and **Copy link** / **Open in Linear**.
- **START:** the project's [run](automations.md#project-runs) when it has
  one, read from this machine and every connected one: its status and
  machine, tickets built (or, with none yet, that its lead is breaking the
  project down), tickets by phase, what failed, the last events, the run's
  **lead**, and **Pause** / **Resume**, **Stop**, **−** / **+** workers and
  **Retry QA**. Under it, one launcher (`project_start`) with three tabs:
  - **Agent** starts one agent session in the project's repository
    (`AgentStartSession`), briefed with the project's name, page, write-up
    and open tickets, and told to file any ticket in the project.
  - **Spec**, offered while the project carries no change, starts a
    [spec-work](#spec-work) session (`SpecBuildStart`) titled after the
    project, told that the project already exists so the change's tickets
    go in it. It shapes the change in the repository's own spec origin when
    there is one at its path, else the machine's default origin.
  - **Run**, offered while no run is active, starts a project run. A project
    with no tickets runs too: its lead breaks it down first.

  Agent and Spec take an optional note ("what should it focus on?") that
  leads the brief. Both sessions are linked to the project as they start
  (`AgentReportSpec` with `linear_project`), so they are listed under
  **AGENTS** at once; the pane stays where it is. The choices read as one
  line — *in* repository *with* agent, model, *on* machine (shown only with
  a remote connected), and for a run the workers and *until* merged or
  reviewed — and a click on one picks the next. The repository defaults to
  the one the project's change or agents live in, else the machine's first;
  the agent to Settings › Harness, and with none set it reads **pick an
  agent** and nothing starts; the model to the brief's. Agent and Spec need
  a repository; a run without one uses `intake.projects` by the tickets'
  team. **Open the project studio** opens the
  [project studio](agent-studio.md#project-studio). A machine whose okena
  predates project runs is named, with a note to update it.
- **AGENTS** (only when there are some): every open agent session started on
  one of the project's tasks, linked to the project or one of its tickets,
  or on its change (`project_sessions`), with who waits on you. A click
  focuses the session.
- **SPEC** (only when the project carries a change): the change as one card:
  its id, phase, the proposal's title and tasks done/total with a bar. A
  click opens its `proposal.md` in the Library, as the session panel's
  change chip does; nothing opens while the change is only on
  `origin/spec/<id>` or not found on this machine. The tooltip says how the
  change was found.
- **TASKS:** the project's tasks counted by status in workflow order
  (`3 Todo · 2 In Progress · 1 In Review · 5 Done`, `state_counts`), then
  every task, open or closed, by status; a click selects the task.
- **MILESTONES:** each with its target date and tasks done/total, counted from
  the tasks in it (`milestone_progress`).
- **DESCRIPTION:** the project's document as Markdown, else its one-line
  summary.

The project is read by `task_group_detail` (Linear's `project` query: up to 250
issues, saying when there are more). A daemon without it still shows the
heading's status and progress and the tasks the list holds, with a note to
update it.

The change a project carries (`project_change`), first match wins:

1. the project's description naming one (``Part of OpenSpec change `<id>` ``
   or `openspec/changes/<id>/`);
2. a session linked to the project (`linear_project` is its name or page URL)
   with a change;
3. the change most of the project's tickets name in their descriptions (on a
   tie, the first named);
4. a session linked to one of the project's tickets with a change.

The change is read by `spec_change_locate`, which needs no session: it looks,
in order, in the roots of sessions on the change, every session link's root,
the workspace's projects holding an `openspec/` tree, and the machine's
registered OpenSpec stores, the same way `spec_change_status` does (spec
worktree, checkout, `origin/spec/<id>`, archive). A daemon without it is asked
`spec_change_status` for a session on the change instead. Changes are read
when the task list loads and when a project is selected.

### On the session panel

Every agent session has a **SPEC** section on its panel; a session on a change
also has one line on the column's summary card. For a linked session,
`spec_change_status` reads the change for it, off the
daemon's workspace lock, looking in this order:

1. `<root>/.claude/worktrees/spec-<id>/openspec/changes/<id>/` (the `/build`
   spec worktree);
2. `<root>/openspec/changes/<id>/`;
3. `git show origin/spec/<id>:openspec/changes/<id>/…`, for a change pushed but
   not merged;
4. `<root>/openspec/changes/archive/*-<id>/`.

The roots are the link's root, the session's directory, and the repositories
its worktrees were cut from. The change is read every 30 s while shown, and at
once when the link changes; ticket states every minute.

The section is a heading (**SPEC**, with a ⋯ menu) over one card
(`okena_core::spec_card` decides what it holds and offers):

- **Title row:** a kind icon (a change, or a ticket when there is no change),
  the proposal's title clamped to two lines, and the phase as a coloured chip
  (`shaping`, `building`, `testing`, `done`; none for a link with no change).
  Clicking the title opens the change, else the Linear project, else the
  ticket.
- **Identifier chips**, each a link, its full name and state on hover: the
  change id opens its `proposal.md` in the Library (in the root it was read
  from; nothing while it is only on `origin/spec/<id>`); the ticket opens in
  Linear, or in the Tasks view when okena has not fetched it; the Linear
  project opens its page when a fetched ticket carries it; the Verify ticket
  like a ticket. A ticket labelled `needs-you` or `failed` is amber.
- A link with no change says "No OpenSpec change yet · Create spec".
- **Progress:** ticked and total tasks, then one row per group (a `Cancelled:`
  group struck through, this session's group highlighted) with its ticket and
  bar; a row opens its ticket.

Under the card: "Linked from <source>" in muted text, with **Undo** as a text
link only when detection made the link, then the other open agents on the
change (a click opens one). The ⋯ menu holds the rest: Open change, Open in
Linear, **New agent on this spec** (when there is a change), Change link…,
Undo auto-link, Make this a task (when there is no ticket), Detect again,
Unlink. A session on its starter's change shows the card with "via the
session that started it" and only the Open entries and New agent.

**New agent on this spec** starts another agent on the same change
(`agent_start_in_group`): its own session, terminal and panel, in the same
directory, carrying the change, listed in this session's group in the Agents
list. See [agent groups](agent-status.md#agent-groups).

The unlinked placeholder is one card: a sentence (not linked; looking…; no
match found; detection failed), one primary button, and the other actions as
text links. The primary is **Link…** (the picker), or **Link** when detection
has a suggestion ("Looks like change X", its reason and confidence, with
Dismiss as a text link). While detection runs there is no action.

On the column's summary card the link is one chip: the phase chip, the title
cut with an ellipsis, tasks done/total, the whole title and anything that
needs a person on hover, a border in amber or red when it does; a click opens
what the title opens. The studio is opened from the panel header's studio
icon, not from this section.

`tasks.md` groups are read as `/build` writes them: a `## N. Title` heading, then
plain `- Linear:`, `- Touches:`, `- Proves:`, `- Model:` and `- Cancelled:`
bullets, then `- [ ]` / `- [x]` tasks. Tasks above the first heading form one
group of their own.

### Needs attention

The section's first line, when the change needs a person, most urgent first:

| Line | When |
|---|---|
| Needs your input | An open ticket has `okena:needs-you` or `cmd-twr:needs-you`, or an agent on the change reported `needs_input` or `blocked`. |
| Agent failed | An open ticket has `okena:failed` or `cmd-twr:failed`. |
| Ready to test | Every group's ticket is closed (with no ticket state, every task ticked), or the agent reported phase `testing`, and the Verify ticket is not closed. |
| Tested: run `/build` to archive | The Verify ticket is done and the change is not archived. |

The sidebar and notifications learn the same through the agents themselves: the
`spec-build` brief tells the agent to report `needs_input` for an interview
question and `ready_for_review` when the change is ready to test, which flags
the session as any agent report does ([agent-status.md](agent-status.md)).
