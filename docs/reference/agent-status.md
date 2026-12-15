# Agent Status

Okena can show what an AI coding agent is doing in each terminal pane: a per-tab
indicator, a dedicated **Agents** section in the sidebar that lists every active
agent across all projects, a matching field in the [remote API](remote.md), and a
desktop notification when an agent finishes or gets blocked.

Two sequences feed it. Programs that speak the **Program Status Protocol**
([`OSC 7501`](#the-program-status-protocol-osc-7501)) report natively — Claude
Code does once Okena answers its support probe. Okena's private
[`OSC 9001`](#the-wire-format-osc-9001) carries the rest, plus the session
identity used for resume.

Claude Code ships a [bundled plugin](#claude-code-integration). Codex has a
[SessionStart hook](../../integrations/codex/README.md) and an exact-ID resume
adapter. OpenCode gets a [generated plugin](#opencode-integration) on every
launch okena makes. The native `okena agent report <agent>` transport captures conversation
identity on Windows, macOS and Linux; it does not depend on a Unix slave PTY.

> The bundled **status** script still requires a POSIX shell and a writable
> terminal device. Native Windows session identity uses the CLI hook instead;
> installing that hook alone does not add OSC lifecycle indicators.

The model is **push-based and open**: the agent reports its own state by writing
a small escape sequence to its terminal. Okena never scrapes the agent's output
or reads its private files — an agent (or a thin hook) tells Okena directly. A
small fixed set of lifecycle states drives color, sort order, and notifications;
a free-form message and optional labels carry whatever the agent wants and are
shown verbatim.

## What you see

- **Tab** — the pane's icon is recolored by lifecycle (blocked = red, error =
  terminal red, working = yellow, done = green, idle = muted). Hovering the tab shows the agent's
  free-form status text.
- **Sidebar → Agents list (sessions)** — the sessions under a heading per
  project (per machine), projects by name and sessions tied to no repo last
  under "No project". Within a project, its machine's orchestrator comes first
  when it runs there, then pinned sessions as arranged, in a primary-tinted
  card, then the rest in the header's sort. A machine whose orchestrator is
  not running has a dashed card on top of the list that starts it. A session's project is the repo of the
  worktrees on its tickets, else the repos it was given, else the checkout it
  runs in (`agent_links::session_repos`). A heading folds its sessions away and
  counts them. A card's badge is its ticket key when it has one (its kind
  otherwise); more tickets add `+N`, and hovering the badge lists them all.
  Cards working in several repos name their projects under the title.
  Agents on one piece of work are one [group](#agent-groups): the members
  are listed under the top session's card as one line each (state dot,
  ticket key, name, state; its last status on hover) on a thin guide line, in
  its project section, after the agents opened in its own panes. A fold row
  under the card counts them and those that need you; folding hides only the
  quiet members.
  While the grid shows the Agents overview, every card and sub-agent line
  has a tick box: ticked means the session has a column in the overview. A row
  above the list counts them ("In overview: 4 of 9") and ticks All or None.
  The boxes read and write the window's hidden set, the same one a column's
  hide button writes, so the choice is per window and survives a restart. They
  are gone while one session is focused or a harness view covers the grid.
- **Sidebar → Agents list, Active view** — see [The Active view](#the-active-view)
  below: the same cards in one flat list, the agents that need you first.
- **Card emphasis** — wherever agent cards and agent rows show in the sidebar
  (both Agents views, sub-agent lines, agent rows in the Projects tree), how
  strongly one is drawn follows its tier (`AgentTier::of`, below):
  *needs you* — a full-strength status bar, a status-coloured wash and edge,
  a bolder title; *working* — a clear bar and a light wash; *idle* (waiting,
  done, stopped) — the whole card at half opacity with a faint bar and no
  wash, back to full opacity under the pointer. The focused card is never
  dimmed. The state label is secondary, coloured only when it asks for you.
  Every colour is a theme colour with an alpha (`CardEmphasis` in
  `okena-views-sidebar/src/agent_card.rs`), so light and dark themes rank the
  same way.
- **File finder (`Cmd+P`)** — also lists the active space's agent sessions,
  live then closed, most recently active first. Typing filters them by name,
  ticket keys and titles, goal, last reported status and project names; a
  match sits above the files with its state at the right, and picking it
  focuses the session (`views/agent_jump.rs`). An empty query lists files only.
- **Sidebar → AGENTS** — a flat, cross-project list of every pane in the
  active space that reports a status and belongs to no agent session (a
  `claude` started by hand in a project); sessions have their own cards in
  the Agents list and under their worktree, and an agent opened in a pane of
  a session is a line under that session's card (a
  [pane agent](#agent-groups)). Sorted by attention (blocked → error → done → working →
  idle), then by project, then by terminal. The title is not a sort key, so
  rows don't swap places while agents retitle their panes.
  Each row shows the lifecycle dot, the terminal name, its project, and the
  free-form text. Click a row to jump straight to that pane. The section hides
  itself when no agent is active, and **Settings → General → Sidebar → Show
  Agents Outside Sessions** (`sidebar.show_agents`, default on) turns it off entirely — the tab
  indicator and notifications are unaffected.

  The list is deliberately cross-project, so a row can point at a project the
  current window isn't showing (hidden set, folder filter). Clicking then zooms
  to that project so the pane is actually reachable — the jump goes through the
  same window-aware `focus_terminal_by_id` as sidebar clicks, cursor navigation,
  notification jumps, and remote focus requests, which also keeps a jump made
  from a fullscreened pane in fullscreen.

  The pane border deliberately stays out of it. A status is sticky — nothing
  but the next status clears it — so tinting the border turned a finished turn
  into a permanent alarm around the pane, and doubled up on the tab indicator
  for any pane that has a tab bar. A pane *not* in a tab group (a new project,
  or any leaf of a plain split) therefore shows its agent only in AGENTS and in
  the notification.
- **Notification** — entering `blocked`, `error` or `done` raises a desktop notification
  (+ sound), suppressed for the pane you're actively looking at. Gated by the
  normal notification settings.

  Raised by the client that **parsed the transition live**. A transition that
  happens while a client is disconnected is not replayed to it when it
  reconnects: the snapshot restores the *indicator*, but re-notifying on every
  reconnect would spam, so it stays silent. Mobile clients get no notification
  at all today.
- **Remote** — `GET /v1/state` includes `terminal_agent_status` per project, and
  a status change bumps `state_version` so subscribed clients re-fetch.
- **Web client** — the same Agents list (sessions per project, sub-agents,
  closed agents, panes outside sessions) and session info panel, a status dot
  on each pane header and tab, and a toast plus a count in the browser tab's
  title when an agent starts waiting on you while the page is connected. No
  desktop notification and no sound.

### The Active view

The Agents tab's view options (the `…` in the list header) choose **Grouped by
project** (default) or **Active first**; `ToggleActiveAgents` (`Cmd+K Cmd+V`)
flips between them. The choice is per window, kept in the window's layout
(`WindowState::agent_list_view`), like its agent sort.

The Active view is one flat list of the live agent sessions of the space
showing — local, remote and devbox sessions alike, since they are all mirrored
into the same workspace — in three sections:

1. **Needs you** — needs input (a permission prompt, a question), ready for
   review, blocked, or a state this build does not know.
2. **Working** — busy.
3. **Recent** — waiting (a turn ended without saying why), done, or stopped.

Within a section, most recent activity (`ProjectData::last_activity_at`) first,
never-active last, then by id so equal agents never swap. Idle agents last
active more than a day ago are left out; a line at the foot counts them and
**Show all** brings them back (until the sidebar restarts). An agent that needs
you or is working is never left out, however old its last activity stamp.

The unit listed is the [group](#agent-groups), placed by the member that asks
most of you (`agent_groups::as_entry`): a group with one agent that needs you
is under "Needs you", and one with a working member is never left out as
quiet. It is drawn as in the grouped view — the top session's card, plus how
long ago it was last active, the other members as lines, each with its own
emphasis. Pins do not apply. A click focuses the session exactly
as in the grouped view. While the pointer is over the list the order is held —
rows keep their places and sections, new ones are appended, gone ones drop —
and it re-sorts when the pointer leaves; the cards restyle live meanwhile.
`NextAgent` steps in the Active order while it is on, through each group's
members after its top session.

The ordering, the cutoff, the hold and the tier are pure functions in
`okena-state/src/active_agents.rs`, unit-tested; the tier also drives card
emphasis above. The view reads only what the desktop mirrors from the daemon
(each session's resolved activity and stamp) and writes nothing the daemon owns.

### Agent groups

Several agents on one piece of work read as one entry, each keeping its own
terminal, state and session panel. A session's group is everything
`agent_tree::arrange` puts under it, in this order of precedence:

1. the session that started it, or that it was started beside
   (`ProjectData::started_by`: set by `okena_start_work`, the orchestrator's
   `okena_start_session`, a [project run](automations.md#project-runs) for
   every agent it starts (under the run's lead), **New agent on this …**, or
   `okena project nest <session> <parent>`);
2. the agent on its task's parent task;
3. the earliest session (workspace order) on the **same task**;
4. the earliest session on the **same OpenSpec change** (the session's spec
   link, else the change it drafts: `ProjectData::spec_key`).

3 and 4 group only sessions on the same machine, and only under a session
that hangs from nothing itself, so a group never loops. The pure parts —
cutting a list into groups, the group's lead, what a folded group still
shows — are `okena-state/src/agent_groups.rs`.

**Pane agents.** An agent opened in another pane of a session's window — a
split of the orchestrator running `claude`, OpenCode in a new tab — is an
agent of its own in that session's group, without a session of its own. The
daemon counts a pane other than the session's agent pane as an agent when
its launch or title names one, its foreground process is a known agent
(probed every 2 s off the loop), or it carries an agent status
(`okena_core::agents::detect_pane_agent`). An identity or a hook event alone
does not count: both outlive the agent. The session's own report
(`okena_report_status`) applies to its agent pane only; a pane agent's
report is sent with its terminal (`AgentReportStatus::terminal_id`), kept in
`AgentSessionState::panes` under that pane, answered by input into that
pane, and dropped with the pane. A session's card shows its agent pane's
state; each pane agent is a line under it (state dot, pane name, state, its
report on hover) and a click focuses its pane. A session with no agent pane
takes the first pane running an agent as its own. Resume works per pane as
for any pane (below).

**Starting another agent in a group.** "New agent on this spec" (on this
task, or beside it, for a session with neither) in the sidebar card's menu,
the session panel's ⋯ menu and the spec card's ⋯ menu sends
`AgentStartInGroup`: a new free-form session in the same directory, linked
to the same task (a link, not a work session: no worktrees, no ticket
moved, and the ticket's [claim](automations.md#ticket-claims) is neither
checked nor written), carrying the same change, named after the group's top session with
its number in the group (`Search #2`), and nested under that top session.
With no agent named, it runs the agent the session runs (else the group's
top session's), and only then the default agent in Settings › Harness, so a
machine with no default set still starts an agent and not a bare shell.
It is briefed to work alongside the others when there is a change or a task,
and starts bare otherwise. A daemon from before groups refuses it, and the
panel says to update it.

Agent status is **runtime-only** — it is never written to `workspace.json` and
does not survive a restart. (The *agent session* below is the part that is
persisted.)

### Stale status

An `OSC 7501` record in `working` or `blocked` ends at the next shell prompt
(`OSC 133 ; A`), and `RIS` (`ESC c`) removes every record, so a program that
dies mid-turn under a shell with prompt marks does not stay tinted. The rest of
this section is about `OSC 9001`.

A `9001` status is removed only by an explicit `st=clear` or by the pane going away.
Nothing ties it to the pane's process, so an agent that dies without sending
`clear` — a crash, `kill -9`, an `exit` that skips its `SessionEnd` hook —
leaves the tab tinted and the pane listed in AGENTS indefinitely. Closing the
pane, or having an agent report again in it, clears it.

Agent status is the agent's own report and changes by itself. The manual
label you sort projects and worktrees by — the [status board](status-board.md)
— is a separate thing; both show at once.

## The data model

| Field | Meaning |
|-------|---------|
| `lifecycle` | One of `working`, `blocked`, `done`, `idle`, `error`. Drives color / sort / notifications. A client deserializes a value from a newer daemon as `unknown` (muted, never notifies). |
| `custom` | Optional free-form text, e.g. `"running tests 3/5"`. Shown in the tab tooltip and the AGENTS row, flattened to one line and clipped. |
| `labels` | Optional flat `{ "key": "value" }` map of extras. Carried on the wire; no UI renders them yet. The three reserved session keys are stripped out before this map is built. Raw terminal output can still contain the original OSC sequence. |

## The Program Status Protocol (OSC 7501)

The general-purpose protocol from the
[spec](https://mitchellh.com/writing/program-status-osc7501): any program can
report `idle`, `working`, `blocked`, `done` or `error` over its pty.

```
ESC ] 7501 ; state=blocked:kind=permission:app=terraform:msg=<base64> ST
ESC ] 7501 ; ? ST        # support probe; Okena replies ESC ] 7501 ; ? ST
```

- **Probe.** Programs (Claude Code among them) emit reports only after the
  terminal answers `?`. Only the pty owner — the daemon — answers, the same as
  `XTVERSION`. Under `session_backend = tmux` / `screen` the probe never reaches
  Okena, so there `OSC 9001` is the only path. dtach passes it through.
- **Records.** A pane holds up to 256 records keyed by `id` (`a/b/c`, no `id` =
  the root record); the least recently updated is evicted. Each report replaces
  its record whole. `state=clear` removes the addressed record and everything
  beneath it, or every record when it has no `id`.
- **Effective status.** The record with the highest attention priority, newest
  on a tie, becomes the pane's agent status: `msg` (else `title`) is `custom`;
  `app` (inherited from the nearest ancestor), `kind`, `progress` and `title`
  are `labels`.
- **Precedence over `9001`.** While a pane has any `7501` record it wins over the
  `9001` status, which keeps being tracked underneath and shows again once the
  records are gone. `9001` still captures the session identity either way, so
  Claude Code with the bundled plugin reports status once, not twice.
- **Lifetime.** `working` / `blocked` end at `OSC 133 ; A`; `done` / `error`
  stay until replaced or cleared. `RIS` removes all records. Process exit is not
  tracked: Okena sees only the pane's shell exit, not a program's inside it.
- **Validation.** A report is checked whole before any record changes. It is
  discarded for a missing or unknown `state`, an invalid `id`, a key over 16
  bytes, a sequence over 4096 bytes, or a `title` / `msg` that is over its limit
  (192 / 2048 bytes decoded), not base64 or carries control characters. A
  malformed pair or an invalid `kind` / `progress` / `app` is dropped and the
  rest applies. Bidi overrides and invisible formatting characters are removed
  from `title` / `msg`.

## The wire format (OSC 9001)

An agent reports its state by writing this OSC sequence to its terminal:

```
ESC ] 9001 ; st=<state> [ ; tid=<terminal-id> ] [ ; msg=<base64> ] [ ; lbl=<base64-json> ] ST
```

- `ESC` is `\033` (0x1B); `ST` is the string terminator `ESC \` (`\033\\`). A
  `BEL` (`\007`) terminator is also accepted.
- `st=` — `working` | `blocked` | `done` | `idle` | `error`, or `clear` to remove any
  status. An unknown/missing `st` leaves the current status untouched.
- `tid=` — the pane the status is *for*, from `$OKENA_TERMINAL_ID`. A pane drops
  a sequence addressed to a different id (see "Choosing the output device").
  Optional: omit it and the receiving pane accepts the status.
- `msg=` — base64(UTF-8) of the free-form `custom` text. Base64 keeps the value
  `;`/`ST`-safe.
- `lbl=` — base64(UTF-8) of a flat JSON object, e.g. `{"stage":"verify"}`.
  Three keys are **reserved**: `agent` (harness id, e.g. `claude-code`),
  `session_id`, and `transcript_path`. When `agent` + a UUID-shaped `session_id`
  are present, Okena captures them into the pane's *agent session* — a sticky
  record (it survives, and is captured on, `st=clear`) that is the basis for
  resuming the session. All other keys are free-form.

  The reserved keys are read from the raw label map and then **removed** from
  it, so they never reach `labels` on the wire. They are also the only part of
  an agent status that gets written to disk, so they are validated rather than
  trusted: `session_id` must be a canonical UUID, `agent` must be ≤64 chars of
  `[A-Za-z0-9._-]`, and `transcript_path` must be absolute and free of `..` and
  ≤4096 bytes. Anything else is dropped — a bad `transcript_path` alone doesn't
  discard the session, a bad `agent` or `session_id` does. The one other
  `session_id` shape accepted is OpenCode's: `ses_` and 1–64 ASCII letters
  and digits (`okena_core::agent_session::is_valid_session_id`).

Everything on this sequence is **untrusted**. Any process that can write to a
pane — including a `cat` of a hostile file, or a remote host over SSH — can emit
it. That is why the values are bounded and validated, why the resume argv must
be shell-neutral, and why `tid=` exists.

For example, to report "done" with a message, from inside the pane:

```sh
printf '\033]9001;st=done;msg=%s\033\\' "$(printf 'all tests passed' | base64 | tr -d '\n')" > /dev/tty
```

This is the same family of in-band signals Okena already understands
(`OSC 9;4` progress, `OSC 133` shell integration); see the contract note in
`crates/okena-terminal/CLAUDE.md`.

### Choosing the output device

Okena exports two variables naming the pane's own slave pty. Prefer the device
named **inside `$OKENA_TTY_FILE`**, fall back to **`$OKENA_TTY`**, and only then
to the controlling terminal:

```sh
if [ -n "${OKENA_TTY_FILE:-}" ] && [ -r "$OKENA_TTY_FILE" ]; then
    live=$(head -n1 "$OKENA_TTY_FILE")
    [ -n "$live" ] && (: >"$live") 2>/dev/null && dev="$live"
fi
if [ -z "${dev:-}" ] && [ -n "${OKENA_TTY:-}" ] && (: >"$OKENA_TTY") 2>/dev/null; then
    dev="$OKENA_TTY"
elif [ -z "${dev:-}" ] && (: >/dev/tty) 2>/dev/null; then
    dev=/dev/tty
fi
```

Both point at the same device; they differ in **when they were written**.

- `$OKENA_TTY` holds the path itself, captured into the pane's environment when
  the pane is first launched. A pane that outlives Okena — any session backend —
  keeps the value forever, so after a restart it names a pty that is gone or,
  because Linux recycles `/dev/pts/N` numbers, now belongs to a *different*
  pane.
- `$OKENA_TTY_FILE` holds a **path to a file** that Okena rewrites on every
  spawn and reattach, keyed by the pane's terminal id (which does survive a
  restart under a session backend). The path is stable, so capturing it once is
  safe; the device it names is always current. This is what keeps a long-running
  agent reporting across an Okena restart.

`/dev/tty` is last because it is frequently the wrong device or no device at
all. Under a session backend it names the **nested** pty: with `session_backend
= tmux` the pane process is tmux, so a hook's controlling terminal is tmux's
pty — and tmux forwards only a fixed allowlist of OSC numbers, which 9001 is not
on, so the sequence dies before reaching Okena. Screen behaves the same way. And
a harness that runs its hooks in a new session has no controlling terminal at
all: **Claude Code does exactly that**, so for it `/dev/tty` never resolves.
Writing to the pane's slave reaches Okena's own reader and bypasses any nested
pty.

> Keep every probe in a subshell. POSIX makes a redirection error on a special
> built-in (`:`) exit the shell, so a bare `: >/dev/tty` aborts the script in
> exactly the no-tty case the fallback is for.

When both paths are stale — an agent still holding the environment of a pane
Okena has since forgotten — a status can still land in the wrong pane. That is
what `tid=` defends against: stamp `$OKENA_TERMINAL_ID` on the sequence and a
pane that isn't the addressee drops it instead of showing another agent's
status.

> **These are capabilities, not just hints.** Unlike an inherited file
> descriptor, a *path* can be reopened, and Linux recycles `/dev/pts/N` numbers.
> A process that outlives its pane (a daemonized dev server, a forking
> postinstall) keeps a way to write into whatever pane later inherits that
> number — and writes to a slave arrive as terminal *output*, i.e. they are
> parsed as escape sequences. It is same-user, so not a privilege boundary, but
> `tid=` guards OSC 9001 only; nothing else on that channel is addressed. The
> pointer file lives in Okena's owner-only runtime directory and is removed when
> its pane is closed; a pointer left behind by a crash is swept at startup once
> the device it names is gone.

## Session resume

The reserved `agent` + `session_id` (+ optional `transcript_path`) labels let
Okena remember which AI session a pane is running and bring it back after a
restart:

- **Captured** in-band from `OSC 9001` `lbl=` (see above), validated as a UUID,
  (or, for OpenCode, as a `ses_` id) and kept on the pane as a *sticky* record
  that survives `st=clear`.
- **Persisted** in `workspace.json`: `project.agent_sessions` holds the current
  terminal attachment; `agent_session_history` retains conversation identities
  independently of terminals and projects, deduplicated by `(agent, session_id)`.
  Partial reports do not erase a known transcript path. The daemon drains all
  captured identities, including multiple sessions in one PTY batch and sessions
  reported by hook or service terminals outside the layout.
- **Retained on the pane** on load. Without a session backend a restore clears
  terminal IDs. Before dropping them, `validate_workspace_data` copies each
  surviving session into its terminal leaf's `pending_agent_resume` field. This
  field is persisted with the layout and moves with the leaf through splits,
  tab reordering, normalization, and cross-project moves.
- **Resumed** by the daemon when the **`auto_resume_agent_sessions`** setting is
  on (see [configuration](configuration.md#session-backend)): 
  `spawn_uninitialized_terminals` consumes the queued session as it gives
  the pane its new terminal id, and runs the harness's resume command (for
  Claude Code, `claude --resume <id>`) as the pane's **startup command**,
  chained after any `on_create` hook so the pane still ends up at an interactive
  shell. Off by default — when off, the session is still re-attached to the
  restored pane and shown, just not auto-run.

The queued entry is consumed only after a successful terminal spawn. A failed
spawn retains it across saves and restarts; a pane respawned after success does
not re-resume. New sibling panes do not inherit another leaf's pending session.
Persistent backends also receive the resume command as their **create-only**
fallback. If the tmux/psmux session still exists, the backend attaches to its
existing process and ignores that command. If the backend session was lost,
it creates the shell with the captured conversation's resume command. Okena
never types a resume command into a potentially live agent. Repeated reads of
an already attached pane do not relaunch it.

Opening a saved session or importing a workspace also re-keys each pane's
session onto its new terminal id, so the identity survives — but nothing is
auto-resumed there. Opening a session is a request to open panes, not to re-run
whatever agent last lived in each of them.

> **What the resume actually resumes.** The record is "the last agent session
> this pane ever ran", not "what was running at shutdown". There is no
> `session ended` signal in the protocol — `st=clear` deliberately keeps the
> session — so a pane where you finished with Claude an hour ago and then used
> for something else will still relaunch `claude --resume <that id>` on the next
> start with auto-resume on. Close the pane to drop its resume attachment.

Which command resumes a session is **per-harness** (Claude Code, Codex, …),
selected by the `agent` id through the harness registry — adding a new agent is
additive, with no core change.

> **Resume argv must be shell-neutral.** The command is composed into the pane's
> shell line, so `okena_core::agent_harness::resume_command_line` refuses any
> argv element containing whitespace, quotes, or metacharacters rather than
> quote per dialect. A harness needing more should ship a launcher script.

The resume attachment follows its pane: it moves with a cross-project drag,
survives the undo window of a soft close, and is dropped on a hard close,
finalized soft close, or shell switch. Orphaned attachments are pruned on load.
Conversation history survives these operations and project deletion. Loading an
older workspace copies valid attachments into history before clearing terminal
IDs. Invalid history records are discarded on deserialization.

History stores identities and transcript paths, not transcript contents. It has
no history browser, automatic expiry, or remote snapshot field yet. Projects and
terminals remain the primary model; no Work grouping is required.

## Claude Code integration

The easiest way is the bundled **Claude Code plugin**, which wires up the
lifecycle hooks for you — no editing of `settings.json`, versioned and cleanly
uninstallable. The [`integrations/claude-code/`](../../integrations/claude-code/)
directory is a Claude Code plugin marketplace.

From a clone of this repo:

```
/plugin marketplace add ./integrations/claude-code
/plugin install okena-lifecycle@okena
```

Once the marketplace is registered, you can enable the plugin non-interactively
instead of the second step, in `~/.claude/settings.json`:

```json
{ "enabledPlugins": { "okena-lifecycle@okena": true } }
```

This is *not* an alternative to the first step: `@okena` names the marketplace,
which has to exist before the plugin can resolve.

Then run `claude` inside an Okena pane and watch the tab + AGENTS section react.

The plugin maps Claude Code's lifecycle hooks to agent states:

| Claude Code hook | State | When |
|------------------|-------|------|
| `UserPromptSubmit` | `working` | You submit a prompt — the agent starts working. |
| `PreToolUse` | `working` | The agent is about to run a tool — work resumes. |
| `PostToolUse` | `working` | A tool finished — work continues. |
| `Notification` (`permission_prompt`, `elicitation_dialog`, `elicitation_url_dialog`) | `blocked` | Claude needs permission or input. |
| `Stop` | `done` | The agent finished its turn. |
| `StopFailure` | `error` | An API error (rate limit, auth, overload) ended the turn instead. The status text is the error message Claude Code shows, else the error code. |
| `SessionStart` | `clear` | A new/resumed session — reset any stale status. |
| `SessionEnd` | `clear` | The agent exited — drop it from the Agents list. |

`Notification` is narrowed by a `matcher` on its `notification_type`. Claude
Code also sends `idle_prompt` ("Claude is waiting for your input") once a
finished turn has gone 60 s without input, and other informational types such
as `auth_success`. Mapping those to `blocked` would turn every finished agent
red a minute after `done`, so they leave the status as it is.

`StopFailure` fires *instead of* `Stop` when an API error ends the turn; without
it the pane stays `working` forever. Interrupting a turn (Esc) fires neither,
and Claude Code has no hook for it, so an interrupted agent keeps the status it
had — `working`, or `blocked` when you dismissed a permission prompt — until
its next prompt.

`PreToolUse` / `PostToolUse` are the recovery edges that the obvious four-hook
mapping is missing: when Claude is `blocked` waiting on you and you answer
(e.g. a permission grant, or answering a question mid-turn), **no
`UserPromptSubmit` fires** — that only fires for a fresh prompt. Without a
"work resumed" signal the pane stays stuck on `blocked` even though the agent is
busy again. Running a tool fires `PreToolUse` (and later `PostToolUse`), which
flips it back to `working`. Ordering is safe: for a permission-gated tool the
sequence is `PreToolUse` (working) → `Notification` (blocked) → you approve →
tool runs → `PostToolUse` (working), and hooks are awaited so the writes never
race — the pane correctly shows `blocked` while you're being asked.

The plugin sets `OKENA_AGENT=claude-code` on each hook command, and the script
mines the hook's stdin event JSON for `session_id` / `transcript_path` and
forwards them in the reserved `lbl=` keys above — that's how Okena learns the
pane's Claude session. It uses narrow regular expressions over Claude's generated
JSON, with no jq dependency: session IDs must be UUID-shaped; paths must be
strings without escapes or control characters. Unsupported paths are omitted
without losing the session ID. A key occurring more than once (for example also
inside `tool_input`) is skipped rather than selecting a potentially wrong value.
This is not a general-purpose JSON parser; it expects Claude's top-level identity
fields. Lifecycle reporting continues even when identity capture is skipped.

It bundles `okena-lifecycle/scripts/okena-agent-status.sh`, invoked via
`${CLAUDE_PLUGIN_ROOT}`. The script writes to the pane's own slave pty — the
device named by `$OKENA_TTY_FILE`, falling back to `$OKENA_TTY` and then
`/dev/tty` — see [Choosing the output
device](#choosing-the-output-device) for why that order. It's a silent no-op
when there's no device to write to.

> **Caveat — sessions created before the pointer file.** A pane's environment
> can only be set when the pane is **first launched**, so a `dtach`/`tmux`/
> `screen` session started by an Okena that predates `$OKENA_TTY_FILE` has no
> such variable — it still falls back to the frozen `$OKENA_TTY` and can go
> silent after a restart. Recreating the pane (which starts a new backend
> session) picks the pointer up; reattaching to the old one does not.

### Manual (without the plugin)

If you'd rather not use the plugin, register the hooks yourself. Copy the script
somewhere on your `PATH`:

```sh
install -m 0755 integrations/claude-code/okena-lifecycle/scripts/okena-agent-status.sh ~/.local/bin/okena-agent-status
```

…then add to `~/.claude/settings.json`. Note the `OKENA_AGENT=` prefix on every
command: without it Okena has no harness id, so it drops the session entirely —
you get the indicator, but no persistence and no resume, with no error.

```json
{
  "hooks": {
    "UserPromptSubmit": [
      { "hooks": [ { "type": "command", "command": "OKENA_AGENT=claude-code okena-agent-status working" } ] }
    ],
    "PreToolUse": [
      { "hooks": [ { "type": "command", "command": "OKENA_AGENT=claude-code okena-agent-status working" } ] }
    ],
    "PostToolUse": [
      { "hooks": [ { "type": "command", "command": "OKENA_AGENT=claude-code okena-agent-status working" } ] }
    ],
    "Notification": [
      { "matcher": "permission_prompt|elicitation_dialog|elicitation_url_dialog", "hooks": [ { "type": "command", "command": "OKENA_AGENT=claude-code okena-agent-status blocked" } ] }
    ],
    "Stop": [
      { "hooks": [ { "type": "command", "command": "OKENA_AGENT=claude-code okena-agent-status done" } ] }
    ],
    "StopFailure": [
      { "hooks": [ { "type": "command", "command": "OKENA_AGENT=claude-code okena-agent-status error" } ] }
    ],
    "SessionStart": [
      { "hooks": [ { "type": "command", "command": "OKENA_AGENT=claude-code okena-agent-status clear" } ] }
    ],
    "SessionEnd": [
      { "hooks": [ { "type": "command", "command": "OKENA_AGENT=claude-code okena-agent-status clear" } ] }
    ]
  }
}
```

### Debugging

If a pane's status looks wrong (stale `blocked`, nothing showing), make the
whole path observable from both ends:

- **The hook end** — set `OKENA_AGENT_STATUS_LOG` to a writable file in the
  pane's environment. The script then appends one line per invocation recording
  the state, the target device, where that device came from, and whether the
  write actually succeeded:

  ```
  2026-06-23T11:30:01+0200 pid=12345 state=working tty=/dev/pts/7 src=file msglen=0 write=ok
  ```

  `src=` is the device's source: `file` (`$OKENA_TTY_FILE`, always current),
  `env` (`$OKENA_TTY`, frozen at spawn — expect it to be stale in a pane that
  outlived an Okena restart), `ctty` (`/dev/tty`), or `none` (nothing was
  writable). A `write=failed` line means the OSC never reached Okena;
  `skip=bad-state` means the state argument wasn't one Okena
  knows; `skip=no-agent` means a `session_id` was found but `OKENA_AGENT` is
  unset, so the session is being dropped; no line at all means the hook didn't
  fire — or, on native Windows, that the script can't run at all.

- **The Okena end** — `okena_terminal::terminal::osc_sidecar` logs every parsed
  `OSC 9001` at `debug` level (`agent-status[<terminal-id>]: <prev> -> <new>
  (changed=…, notify=…)`), including ignored/unknown/clear cases, so you can see
  what Okena received and decided. Raise the log filter to `debug` to see them.

## OpenCode integration

OpenCode (`opencode`, v2) has no hooks and no config flag, but loads plugins
and reads extra config from `OPENCODE_CONFIG`, layered over the user's own.
On every OpenCode launch okena makes (and every restart) with **Settings →
Harness → Give launched agents okena's MCP server** on, it writes into the
profile directory:

- `agent-opencode.json` — okena's MCP server (`mcp.servers.okena`, `okena
  mcp`) and the plugin below (`plugins`), in OpenCode's v2 config spelling;
- `agent-opencode-plugin/` — a small status plugin (`index.js`,
  `package.json`), rewritten each time with the path of this `okena` binary;

and hands the config over as `@okena-env:OPENCODE_CONFIG=<path>` (see
[configuration](configuration.md#agent-options)). Launches run with
`--standalone`: OpenCode's shared background service ignores the launching
process's environment, a private server inherits the pane's, so the MCP server
and the plugin know their pane through `OKENA_TERMINAL_ID`.

The plugin subscribes to OpenCode's event stream and runs `okena agent-event`
for the root session (subagents run in child sessions, whose turns are not the
pane's):

| OpenCode event | Signal | State |
|----------------|--------|-------|
| `session.execution.started` | `turn-started` | working |
| `permission.asked`, `form.created` (any session) | `needs-input` | needs input |
| `permission.replied`, `form.replied`, `form.cancelled` | `tool` | working |
| `session.execution.succeeded` / `failed` / `interrupted` | `turn-ended` | waiting |
| `session.usage.updated` (kept, sent after the turn) | `usage {"cost_usd": n}` | the session's cost |

A new root session (`session.created` without a parent, or the first turn of
a resumed one) is reported with `okena agent report opencode`, a
`SessionStart`-shaped event with its `ses_` id: that is the identity the
`opencode` harness resumes with `opencode --session <id>`. The signals run one
at a time, in order, each with a 10 s limit. Without the plugin (injection
off, or a plugin that failed to load), the daemon reads OpenCode's permission
prompt off the screen ("Permission required" with "Allow once" / "Always
allow" / "Reject") and shows the session as needing input while it is there.

Not supported for OpenCode: the usage bars and the AI account proxy (OpenCode
bills through whichever provider it is configured with), skills and subagents
loaded into the session (their paths go in the brief, as for Codex), and the
OSC 9001 identity route for an `opencode` started by hand.

### Native conversation capture and other agents

Install the [Codex hook](../../integrations/codex/README.md) or update the
Claude lifecycle plugin. Their root `SessionStart` events invoke
`okena agent report codex` or `okena agent report claude-code`. The helper
reads bounded JSON from stdin, forwards only identity fields through the
existing authenticated API and always exits successfully. Outside an
Okena pane it does nothing, without creating or changing profiles. The daemon
requires the pane's existing owner; reporting cannot create a closed pane or
select the focused project. A pane no client has attached since a daemon restart
still records the reported identity without being attached.

Both built-in adapters accept only root `SessionStart`, including resume,
clear/new and fork sources. A late `SessionEnd` or a subagent's event cannot
replace the current attachment. Codex may deliver a new conversation's start
only with its first prompt. Use `codex --no-daemon` with these hooks: a shared
Codex server can otherwise run hooks with another client's pane environment.
Automatic Codex recovery uses `codex resume --no-daemon <uuid>`. Claude uses
`claude --resume <uuid>`, OpenCode `opencode --session <ses_id>`. A direct program with no arguments or a recognized
bare resume selector uses the latest reported ID. Direct programs with other
options or prompts, and arbitrary wrapper scripts, keep their configured
launch: recovery must not discard sandbox, permission, model or plugin flags.
Install hooks persistently so a new resumed process captures later changes.

Inspect an attachment without starting a process:

```text
okena agent show <terminal>
```

The JSON response contains `session`, `resumable`, `auto_resume`, and `attached`.
Any authenticated client may call it, paired remote devices included; the state
snapshot itself carries no session identity.
`attached` means a terminal model is attached to the daemon; it is not proof
that an agent is currently running. A remembered identity means the last
reported conversation, including an agent that subsequently exited.
`resumable` means its adapter can construct a safe resume command; a configured
direct launch with additional options is still preserved as described above.

For another adapter, implement `AgentHarness::session_from_hook` and
`resume_command` in the GPUI-free `okena-agent-harnesses` crate, register it in
`build_registry`, and have its root lifecycle hook call `okena agent report
<adapter-id>`. Reject child-session reports and preserve the exact session ID.
Override `can_rewrite_resume_args` to recognize replaceable bare session selectors;
its default permits only an argument-free direct launch.
The existing OSC 9001 protocol remains available for status and other senders.
