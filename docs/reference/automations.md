# Automations

The daemon starts agents on its own: on a schedule, when a GitHub workflow run
finishes, or when a Linear ticket gets a label. It also approves trusted
authors' PRs and posts to Slack. Everything is configured under `automations`
in `settings.json` and runs in the daemon, so it keeps going with no client
connected. On a devbox that is the point: the laptop sleeps, the devbox does
not.

Code: the pure part (config, cron, run matching, decisions, state) is
`crates/okena-automations`; the loop doing the I/O is
`crates/okena-daemon-core/src/automations/`.

## How it runs

One loop wakes a second past every minute boundary. It follows the
[ticket claims](#ticket-claims) this machine holds, then reads
`settings.automations`; with `enabled: false` it does nothing more. It starts and
tells agents through the same actions a client sends (`agent_start_session`,
`task_start_work`, `agent_send_instruction`, `agent_close`), over the daemon's
own bridge, so a session it starts is like one you started: it shows in the
sidebar and the Agents list, with hooks, resume and status.

What it remembers between minutes and restarts is
`<profile>/automations_state.json`: each job's open sessions, recent runs,
held firing and the GitHub runs it has seen, and the intake's ledger. Minutes
that pass while the daemon is down are not replayed.

## Jobs

```jsonc
"automations": {
  "jobs": [
    {
      "name": "Staging QA",
      "project": "nance",            // id, name or path of a project on this daemon
      "trigger": {
        "kind": "github_runs",
        "repo": "",                  // owner/name; empty reads the project's origin
        "poll_minutes": 2,
        "watches": [
          { "workflow": "main.yml", "branch": "main", "conclusions": ["success"],
            "require_jobs": ["release"], "report_jobs": ["e2e-tests"],
            "label": "staging release" }
        ]
      },
      "run": { "kind": "skill", "name": "staging-qa" },
      "on_conflict": "append",
      "append_limit": 8,
      "model": "opus",
      "notify": true
    },
    {
      "name": "Morning triage",
      "project": "nance",
      "trigger": { "kind": "schedule", "cron": "0 9 * * mon-fri", "timezone": "Europe/Amsterdam" },
      "run": { "kind": "prompt", "prompt": "Go through yesterday's Sentry issues and …" }
    }
  ]
}
```

- **`trigger`**
  - `schedule`: a five-field cron expression (`*`, `a-b`, `*/n`, `a-b/n`, lists, month and weekday names, `@daily` and friends; both day fields restricted means either matches). It runs in `timezone` (IANA), else the host's.
  - `github_runs`: polls each watch's newest completed runs through `gh` (ETags, so an unchanged list costs no quota). The first poll only remembers what is there, so adding a job never fires on history. A run fires when its conclusion is listed (empty list: any) and every `require_jobs` job succeeded (`build` also covers matrix children `build / …`). Every new matching run of one poll goes to one firing.
  - `manual`: only `okena automations run`.
- **`run`**: `prompt` (the text), `skill` (`/<name>`), or `command` (the body of the project's `.claude/commands/<name>.md`). A GitHub firing adds a `[github]` block per run: workflow, run number, conclusion, sha, title, branch, the named jobs' outcomes and the run's URL.
- **The session**: a free-form agent session rooted at the project, named after the job, tagged `{"kind": "automation", "job": <id>}`. `agent_command` and `model` override the harness defaults; with no agent command anywhere it runs `claude`.
- **`on_conflict`**, when a session the job started is still open:
  - `skip` (default): do nothing.
  - `restart`: close it and start afresh.
  - `stack`: start another beside it.
  - `append`: send the firing into the newest session once its agent is idle at its prompt. Until then it is held, and later firings merge into it. After `append_limit` appends (0: no limit) the next firing restarts instead. `append_prompt` replaces the default "continue with the same instructions" text.
- **`notify`**: post to Slack when a run starts.

### Prompts from knowledge

A job's `prompt` and `append_prompt`, and an intake trigger's `note`, are
rendered like a [launch brief](knowledge.md#template-syntax) on the machine the
automation runs on: `{>name}` is the partial `templates/partials/<name>.md`
from the first knowledge root that has it, so a team keeps the prompt in its
knowledge store and the job only names it (`"prompt": "{>morning-brief}"`).
A job's prompt can also use `{job}` and `{project}`; an intake note `{key}`,
`{title}`, `{url}` and `{trigger}`. An empty `append_prompt` sends the
`automation-append` partial. A placeholder or partial that names nothing is
left as written and logged. Write `{{` and `}}` for literal braces.

## Linear label intake

```jsonc
"automations": {
  "intake": {
    "enabled": true,
    "label_prefix": "okena",
    "projects": { "NAN": "nance", "*": "okena" },   // team key → project on this daemon
    "teams": [],                                     // empty: every team
    "require_assigned_to_me": true,
    "interval_seconds": 60,
    "max_concurrent": 3,
    "triggers": [ { "name": "build", "note": "", "model": null } ]
  }
}
```

1. **Pick-up.** Each round polls the task connection (`connection`, else the first Linear one) for open tickets with a trigger label (`okena:build`). With `require_assigned_to_me` it only takes tickets assigned to the connection's own user.
2. **Skipped tickets.** A ticket is skipped when it carries `okena:running` (it is [claimed](#ticket-claims) on some machine), `okena:done` or `okena:failed`, when the ledger is already working on it, when an active [project run](#project-runs) owns it, or when its team is not listed. A ticket with two trigger labels gets one comment asking for one.
3. **Starting work.** Oldest change first, while fewer than `max_concurrent` are working, the round does the following:
   - It writes the ledger row.
   - It starts work as the Tasks pane does (`task_start_work`: branch, worktree, agent with the task brief), as an automation's start (`claim: "automation"`). The start [claims](#ticket-claims) the ticket first: `okena:running` and a comment naming this machine, the session and the branch, with the trigger label and the model. A ticket claimed meanwhile on another machine, or one whose claim loses a race, is not started; its ledger row reads `gone` with the reason, and nothing is written to the ticket.
   - The agent is the trigger's `agent_command`, else `harness.agent_command`, else `claude`: an automation's start always launches one, and one whose reply has no agent session fails the ledger row at once with the reason (see [project runs](#project-runs) for what an automation's start reuses).
   - The trigger's `note` is added to the brief, and a `model:<name>` label on the ticket picks the model. `<name>` goes through `intake.model_aliases` first (`{"fable-5.1": "claude-fable-5-1"}`); a name that is a family and a version (`opus-5`, `sonnet-5`) otherwise runs the family alias (`opus`, `sonnet`), as cmd-twr did.
   - It moves the ticket to In Progress.
4. **Following the agent.** Later rounds check each agent session and the branch's PR through `gh`, by the claims' [release rule](#ticket-claims).
   - **Done:** the PR merged, the agent reported `done`, or the session waits for review, was closed or was deleted with its PR open. This writes `okena:done` in place of `okena:running`, and a comment with the PR.
   - **Failed:** the session was closed or deleted without a PR, or its PR was closed unmerged. This writes `okena:failed` in place of `okena:running`, so the trigger label does not pick the ticket up again at once.
   - Remove `okena:failed` (or `done`) from a ticket to run it again.

`okena automations intake --dry-run` lists what a round would start without
writing anything.

The intake itself does not supervise the agent beyond that. A trigger with
`"loop": "reviewed"` or `"merged"` hands the session to a [loop](#loops),
which feeds CI failures and review threads back, and checks a "done" claim
against the PR. The agent reports its own state through okena's MCP
(`docs/reference/agent-status.md`).

## Ticket claims

The ticket in the tracker is the one place every okena looks, so it is the
lock that keeps two agents off one ticket: a laptop and a devbox do not see
each other's sessions (the laptop sees the devbox's, not the other way
round), but both read the ticket. Every start of work on a ticket, on any
machine and whether or not the intake runs there, claims it first
([ADR-0013](../decisions/0013-ticket-claims.md)).

**The claim** is the label `<prefix>:running` (`automations.intake.label_prefix`,
default `okena`) and a comment:

```text
🛠 okena is working on this on `devbox` (session `ENG-123`, branch `feat/eng-123-export`).
Picked up from `okena:build`, model **default**.

`okena-claim:3f9a1c2b7d`
```

The token tells this claim's comment from every other one. An older okena's
intake already skips a ticket carrying `okena:running`, so a claim keeps it
away too; its own pickup comment (`okena picked this up on `devbox``) reads as
a claim by that machine.

**Starting.** `task_start_work` passes through the daemon's claim step before
anything is created (`crates/okena-daemon-core/src/claims.rs`, off the command
loop and the workspace lock). The step reads the ticket and its comments:

| `claim` on the start | A claimed ticket | A free ticket |
|---|---|---|
| `check` (default: Tasks pane, launcher, an agent's `okena_start_work`) | refused: `claimed elsewhere: ENG-123 is being worked on on `devbox` by session `ENG-123`` | claimed |
| `override` (a person's **Start anyway**) | claimed over the old claim | claimed |
| `automation` (label intake, project runs) | refused | claimed |
| `keep` (a project run's QA on its Verify ticket) | started, nothing claimed | started, nothing claimed |

A start claims its task and every task in `also`; a coordinator over picked
tasks claims none (each agent it starts claims its own). The start also
refuses, unless overridden, a task an open work session on the same daemon
already works on (`ProjectData::is_work_on`), which covers a provider or team
without the label. A provider that cannot carry a claim (Azure DevOps has no
label writes here; a Linear team without the label) starts unclaimed, with a
line in the log.

**Races.** Two machines that read a ticket in the same moment both find it
free and both claim it. After writing its comment, each reads the comments
again. Of the claim comments written since it read the ticket, the earliest
wins (equal times: the smaller token). The other takes its comment back,
leaves the label (the winner's too), and refuses the start before anything
is created. An older okena's intake writes its label after starting, so a
start racing it within the same seconds is not caught.

**A start that fails** after its claim takes back what the claim wrote: its
comment, and the label when the claim added it.

**Releasing.** One rule decides when work on a claimed ticket ended
(`okena_automations::claims::end`), from the session and its branch's PR:

| Session | PR | Outcome |
|---|---|---|
| any | merged | done |
| agent reported `done` | none or open | done |
| waits for review, closed, or deleted | open | done |
| closed or deleted | none, or closed unmerged | freed |
| open (or waiting for review) | anything else | held |

*Done* writes `<prefix>:done` in place of `<prefix>:running` and a comment
with the PR. *Freed* takes the label and the claim comment off, so the
ticket can be picked up again; the intake writes `<prefix>:failed` instead,
and a project run its own failure, since their trigger would otherwise pick
the ticket up again at once. The intake and project runs end their own claims;
every other start's claim is kept in `<profile>/ticket_claims.json` and
followed each minute, whether or not automations are enabled. A machine only
ever ends the claims it made; a ticket claimed elsewhere is never released
here.

**Handover.** A session [moved to another machine](handover.md) is claimed
there (over the sender's claim, as an override); the sender then takes only
its comment back and stops following it. A receiver from before claims leaves
the sender's label behind.

**What does not claim.** Helpers on a task are not work on it: refine and
break-down agents, **New agent on this task** (`AgentStartInGroup`), a
free-form session started with `okena_start_session`, and `spec_build_start`
neither check nor claim. Work they lead to starts through `task_start_work`
(the intake's labels or `okena_start_work`) and claims there.

**Clients.** The Tasks pane and the launcher check the sessions the desktop
shows, its own and every connected machine's, before sending a start: a task
an open work session is on shows **Open session** and **Start anyway** instead
of starting. A daemon's refusal shows where the ticket is claimed and **Start
anyway** (in the launcher: choose the task again). An older daemon ignores
`claim` and claims nothing.

## PR auto-approve

```jsonc
"automations": { "auto_approve": { "enabled": true, "authors": ["alice", "bob"] } }
```

About once a minute it looks at the open PRs `gh`'s user is asked to review,
across every repository. It approves, with no comment, those whose author is
listed, that are not drafts, not already approved by that user, and whose
checks rolled up to success. It is off by default, and with no authors it
approves nothing.

## Unattended-box chores

Two settings for a machine nobody watches, both checked each minute:

- **`fable_fallback`** (on by default): when an agent's screen ends on
  Claude's "You've reached your Fable limit" dialog, okena picks its
  "Switch to … and continue" row, so the turn carries on on the other model
  in the same conversation.
- **`main_pull`** (`enabled`, `interval_minutes` 30, `projects`, empty for
  every project that is not a worktree): fetch each project's default branch
  and fast-forward it. A checkout on that branch moves only when its tracked
  files are clean; on another branch, the local default branch is updated in
  place. Nothing is ever merged or rebased.

## Settings → Automations

The Settings page configures one machine at a time: this one, or any
connected remote, picked at the top. It edits that machine's
`settings.automations` (a remote's over its connection), sets the Slack bot
token into that machine's `automations_secrets.json` (write-only: the page
only learns whether it is set), and shows whether GitHub (`gh`), Linear (the
intake's task connection) and Slack (`auth.test`) answer there. Jobs can be
added, edited, run now and deleted; intake and auto-approve have a Dry run.

## Slack

```jsonc
"automations": {
  "slack": {
    "channel": "",               // channel id; empty DMs dm_user
    "dm_user": "you@example.com",// member id or email
    "events": { "job_started": true, "intake_started": true, "intake_finished": true,
                "approved": false, "errors": true, "loop_escalations": true,
                "orchestrator": true }
  }
}
```

The bot token lives in `<profile>/automations_secrets.json` (mode 0600), never
in settings, which every client is sent:

```json
{ "slack_bot_token": "xoxb-…" }
```

The same file holds the `onepassword_token` secret, the 1Password
service-account token [secret files](worktrees.md#secret-files) are fetched
with. Both are set with the `automations_set_secret` action.

The token needs `chat:write`. It also needs `users:read.email` to DM by email,
and `im:write` to open the DM. Posting is outbound only; replies in Slack do
not reach agents yet.

## Loops

A loop carries an agent session's pull request to a goal without you
chasing it. The supervisor is code, not a model. Each minute it reads the
PR (one `gh api graphql` call: state, head commit, mergeability, review
decision, threads, checks, auto-merge, requested reviewers), looks at the
agent, and wakes the agent with a nudge when there is something new for it.

- **Goals.**
  - `reviewed`: approved, CI green, no unresolved review threads.
  - `merged`: GitHub says MERGED, and nothing less.
- **Setting one.** Any of these sets the goal; `off` (or **Stop loop**) ends the loop:
  - the agent panel's **Loop until merged** button (it raises a loop running to `reviewed`, too);
  - `okena project loop <session> --goal reviewed|merged|on|off`;
  - `"loop": "reviewed"` or `"loop": "merged"` on a job or an intake trigger, which loops the session it starts. An intake loop starts out knowing the ticket's branch.
- **Finding the PR.** The supervisor takes the first it finds: a PR the agent registered or a removed worktree left (tracked), then the newest open PR of a branch the session works on (the intake's branch, branches the agent pushed, worktrees of its tasks, its own checkout). Until one exists the phase is `implementing`.
- **Phases.** `implementing` → `pr_open` (CI not reported yet) → `ci_and_reviews` → `done` (reviewed) or `merged`. A loop also ends `failed` (budget spent, PR closed unmerged) or `cancelled` (stopped, session closed). The agent panel shows the phase, the nudges used and who the loop waits on.

### What wakes the agent

One nudge per new fact, the most blocking first, and only when the agent is
idle at its prompt. A working agent finishes its turn first, and the fact
waits. Each nudge is a flow from the knowledge store
([knowledge.md](knowledge.md#flows)), so a team can rewrite any of them.

| Fact | Flow | Told again when |
|---|---|---|
| The branch conflicts with its base | `loop-conflict` | on a new head commit |
| CI failed, with nothing still running: the failing checks and the last 60 lines of the first failing run's log | `loop-ci-failed` | on a new head commit, or another set of failing checks |
| Unresolved review threads, or changes requested | `loop-review` | the thread count rises; changes are requested on a new head |
| The branch is behind a base it must be up to date with | `loop-behind` | on a new head commit |
| The agent reported `done` or `ready_for_review` with work left for it | `loop-not-done` | it reports again |
| Idle `stall_minutes` with work left for it | `loop-stalled` | after it has worked and stopped again |

The same facts can be sent by hand, without a loop. In the agent panel a PR
card's obstacle chips are buttons while the agent runs: `N unresolved` and
`changes requested` send `loop-review`, `conflicts` sends `loop-conflict`,
`behind base` sends `loop-behind`, and the popover of a failing CI chip ends
with **Ask the agent to fix**, which sends `loop-ci-failed` with the failing
checks and no log. The tooltip says what will be asked. The daemon renders the
flow (`prompt_render`), so a knowledge store's override applies. The leading
`[okena loop]` becomes `[okena]`, so the agent does not take the message for a
running loop. While the agent is stopped, the chips only say so. Wherever the
same card is drawn without a session, such as a task's detail, the chips are
plain. On every PR card a click on the `PR #N` chip opens the pull request,
and the small copy button joined to its right copies its link.

The `review required` chip gets the PR reviewed and carried to merge. It is a
button wherever the card belongs to an open session, running or stopped,
since the daemon does the asking and the loop does the waiting; drawn without
a session it is plain. A click opens a picker that reads the PR once
(`pr_review_candidates`, one `gh api graphql` call) and lists people, best
first:

1. GitHub's suggested reviewers for the PR (`suggestedReviewers`);
2. `merge.reviewers`, starting from the login the rotation asks next;
3. up to five people who reviewed the repository's 15 most recently merged
   PRs, those with the most reviews first.

The PR's author is never offered, since GitHub refuses it, and each login
appears once, in the best place it ranks. Each line shows the login, the
name when GitHub has one, why the person is offered, and `requested` when
their review is already requested. **Next in rotation** heads the list: it
asks the reviewer already requested, else the rotation's next login, else
the first person listed.

A click (`pr_request_review`, on the daemon that owns the session):

- marks a draft ready for review (`gh pr ready`): asking for a review says
  the PR is ready, and a loop neither asks reviewers on a draft nor arms
  auto-merge on one. If that fails, nothing else happens and the error says why;
- requests the review (`gh pr edit --add-reviewer`), unless that person's
  review is already requested. Taking the rotation's next login moves the
  shared rotation on, as the loop would;
- loops the session to `merged`: a running loop keeps going with its goal
  raised, otherwise a new loop starts on this PR. The loop records the
  reviewer, so it asks nobody else, and reminds and escalates from now;
- tells the agent with the `loop-review-requested` partial: a review was
  requested from that person and okena carries the PR to merge, so it waits
  and addresses review threads rather than acting on its own. A stopped
  agent is not told; the loop wakes it once it runs again.

The chip then reads `review requested · <login>`, and the loop strip under the
card shows the phase. While automations or loops are turned off on the
machine, the picker says so and offers nobody. A machine running an older
okena gets the usual "update it" message.

Waiting is free. CI running, a reviewer who has not reviewed, or GitHub not
having merged yet spends no nudge, and an agent that stops to wait for them is
not nudged. A loop can wait a weekend for a review and still have its whole
budget on Monday. After `max_nudges` nudges, the next fact ends the loop as
failed, and you are told.

### Reviewers and merging

These steps never spend the budget:

- **Asking a reviewer.** Once CI is green (or at once with `wait_for_ci_before_review: false`), the loop asks the next login from `merge.reviewers`. The list is shared across loops, so each loop takes the next login, and the PR's author is skipped. A PR that already has a review request keeps that reviewer. A reviewer picked from the `review required` chip is the loop's reviewer from then on.
- **Reminding.** After `remind_minutes` without a review, while nothing is left for the agent, the loop leaves a comment mentioning the reviewer (the `loop-remind-reviewer` partial).
- **Escalating.** After `escalate_minutes` you get a notification, and a Slack post with `slack.events.loop_escalations`. The same path tells you when a PR is closed unmerged or the budget runs out.
- **Auto-merge** (`merged` only). The loop arms auto-merge with `gh pr merge --auto --<method>` on a non-draft PR. If GitHub clears it (a merge-queue eviction), it is armed again once per new head commit. **Stop loop**, `--goal off`, closing the session, and switching the goal to `reviewed` all disarm the auto-merge the loop armed (`gh pr merge --disable-auto`).

### Config

```jsonc
"automations": {
  "loops": {
    "enabled": true,
    "default_goal": "merged",         // what `--goal on` and a loop set without a goal mean
    "stall_minutes": 20,
    "max_nudges": 8,
    "merge": {
      "method": "squash",             // squash | merge | rebase
      "reviewers": ["alice", "bob"],  // asked in turn; empty asks nobody
      "remind_minutes": 60,
      "escalate_minutes": 240,
      "wait_for_ci_before_review": true
    }
  }
}
```

Loops run inside the automations loop, so `automations.enabled: false` pauses
them too. Their state is kept in `automations_state.json` (`loops`), along with the
30 most recent loops that ended. `okena automations status` and the
`loop_status` action list them.

## Orchestrator

One agent session per machine that sees every other session and, as far as
its autonomy allows, steers them: the place to ask what is going on and to
tell work to start or change, from the desk or the phone. In the sidebar's
Agents list it leads the section of the repo it runs in; while a machine's
(this one's, or a connected remote's) is not running, a dashed
**Orchestrator** card on top of the list starts it. Open it there, from Settings → Automations → Orchestrator → **Open**, or
with `okena orchestrator`. The daemon remembers its session in
`automations_state.json`: opening it again hands back the open one (resuming
its agent if it was stopped), and a closed one is replaced by a new session.
It is a session like any other, so it shows on every client and survives a
restart.

```jsonc
"automations": {
  "orchestrator": {
    "enabled": true,
    "mode": "act",            // observe | nudge | act
    "model": "fable",         // optional; else the agent CLI's default
    "agent_command": null,    // optional; else harness.agent_command, else claude
    "project": ""             // where its session runs; empty: the first git checkout that is not a worktree or the home folder
  }
}
```

Its tools come from okena's MCP (`okena mcp`). Each call carries the
caller's terminal, and the daemon checks the caller before doing anything:
the orchestrator session gets the tools its mode allows, every other session
the read tools (and see below for the sessions it started). A refused call does nothing and says which mode it
needs. The mode is the daemon's to enforce, not the prompt's.

| Mode | Tools |
|---|---|
| `observe` | `okena_list_sessions` (id, name, project, machine, branch, task, activity, reported state and question, PRs, loop, the [OpenSpec change](specs.md#spec-work) it is on), `okena_read_session` (the same, plus path, worktrees, suggestions, its pending wake and the last lines of its agent's screen) |
| `nudge` | the above, `okena_message_session`, `okena_wake_me { in_minutes \| at, reason }`, `okena_notify { title?, text }` |
| `act` | the above, `okena_answer_question` (only to a session waiting on a question), `okena_stop_session { close? }`, `okena_start_session { project, goal, branch?, name?, model? }` (with `branch`, on a new worktree of it); the new session is listed under the session that started it, `okena_loop_session { session, goal: reviewed \| merged \| off }` |

Any session, whatever the mode, may also use `okena_message_session` and
`okena_answer_question` on the sessions it started, and on theirs (by
`started_by`, as the agents list nests them): a coordinator steering the
agents it started with `okena_start_work`. Nothing else they can do grows.

A session is named by its id, its name, its task key or a branch it pushed.
No tool acts on the caller's own session.

**Wakes.** A session only runs during a turn, so `okena_wake_me` is how the
orchestrator watches anything. One wake per session: a new one replaces the
old. Each minute the automations loop sends every due wake whose session is
idle at its prompt, through the `orchestrator-wake` partial
(`[okena] Wake: <reason>`); a session still working gets it on a later
minute, and a closed one loses it. A wake is taken out before it is sent, so
a failed delivery is not repeated. Wakes are kept in
`automations_state.json` and survive a restart. Like loops, they pause with
`automations.enabled: false`.

**Notifications.** `okena_notify` shows a notification on every connected
client, and posts to Slack when Slack is set up and
`slack.events.orchestrator` is on.

**Its brief** is the `orchestrator` flow ([knowledge.md](knowledge.md#flows)),
overridable from a knowledge store like any other: answer first and briefly,
name sessions by ticket or branch and project, start real sessions rather than
subagents, say what a refused tool would have done, and watch with
`okena_wake_me`. It is told the mode when it starts; a mode changed later is
enforced at once but only learned by the agent when a tool is refused.

## Project runs

A project run builds a whole Linear project with agents: each ticket in
blocked-by order, up to N at a time, each carried by a [loop](#loops) to its
PR goal, then QA on the Verify ticket. Code dispatches; agents only build,
test and file fixes. Start one from the **Run** tab of a project in the Tasks
view (`docs/reference/specs.md#a-linear-project-in-the-tasks-view`) and watch
or steer it there or in the project studio
(`docs/reference/agent-studio.md#project-studio`).

```jsonc
// ActionRequest::ProjectRunStart { spec }
{
  "provider": "linear",          // the task connection; a name this machine lacks falls back to its Linear one
  "group_id": "<project id>",
  "repo": "",                    // the repository's project; empty: intake.projects by the tickets' team (refused when the project has no tickets yet)
  "max_parallel": 3,             // 1..12
  "goal": "merged",              // or "reviewed"
  "agent_command": "claude",     // null: this machine's default; neither refuses the start
  "model": null,
  "verify": null,                // the Verify ticket's key; null: told apart by title or label
  "max_qa_rounds": 3,
  "wireframe": false             // hold build tickets until a wireframe of the change is approved
}
```

A project with no tickets runs too: its lead is briefed to break the project
down (`project-run-lead-empty`, with the project's write-up) and files the
tickets in the project with `okena_create_task`; the run reads them the next
minute and builds them like any others. Until then the run has nothing to
start and does not end.

Starting needs `automations.enabled` and `automations.loops.enabled`, no
other active run on the same project, and an agent: the spec's
`agent_command`, else `settings.harness.agent_command`. With neither the start
is refused ("pick an agent for the run, or set a default agent in Settings ›
Harness"); a run never starts workers with no agent. The agent it resolved is
kept on the run (`spec.agent_command`), so a later change to the default does
not change who builds it. A run kept from before this rule resolves its agent
the same way at its next start of anything, and fails that ticket with the
same message when there is none. A run is kept in
`automations_state.json` (`runs`, the last ten finished ones too) and goes on
after a restart. With `automations.enabled: false` every run waits.

Each minute, and right after any control, an active run:

0. **Keeps its lead.** A run opens one lead session of its own before it
   starts anything: an orchestrator scoped to this run, in the repository's
   main checkout (no worktree), named `Run: <project>`, with the run's agent
   and model, `AgentPurpose::Automation { job: "project-run:<run id>" }` (not
   the machine's orchestrator, which stays its own) and the
   `project-run-lead` flow as its brief. It is told the run, its tickets and
   their order, and that okena dispatches: its job is to watch the workers,
   answer and unblock them, steer them and keep the person told, and to start
   no worker itself. With `automations.orchestrator.enabled` its tool calls
   are held to the orchestrator's mode, as the orchestrator's are; otherwise
   it has the read tools and messages and answers the agents nested under it.
   After any minute in which events were logged it is sent them
   (`project-run-lead-update`); when the run is stopped, done or failed it is
   told to write the person a summary (`project-run-lead-end`) and is left
   open. Opening it nests the run's sessions still open under it, so a run
   kept from before leads gets one too (`ProjectRun::lead_opened`). A lead
   that cannot be opened is retried each minute (`last_error`), and workers
   meanwhile nest under the first of them, as before. A lead a person closed
   is not opened again: the run goes on, driven by the daemon, and agents it
   starts after that nest under nothing.
1. **Reads the project** — its tickets (`task_group_detail`), their blocked-by
   relations (`group_blockers`: Linear's `inverseRelations` of type `blocks`,
   one request) and the Verify ticket's sub-issues.
   - A ticket new to the run is the **Verify** ticket (its title starts with
     "Verify", or it has a `verify` / `*:verify` label), a **fix** when QA has
     already failed, else a **build** ticket.
   - A ticket closed in Linear is done (or skipped when canceled), whatever
     the run thought.
2. **Follows each started ticket** through its session:
   - the loop's `merged`, or `done` for `reviewed`, makes it **done**;
   - a failed loop, a session closed before the goal, or a deleted session
     makes it **failed**;
   - with no loop, the agent reporting `done` is enough.

   The outcome is written to the ticket as the intake writes it
   (`<prefix>:done` / `:failed` and a comment).
3. **Starts what is ready**, while it is running.
   - A build or fix ticket waits until every blocker in the run is done or
     skipped, and every blocker outside the run is closed.
   - Tickets marked **Start now** go first and ignore both the blockers and
     the cap; the rest go in key order, up to `max_parallel` working at once.
   - While the run's change wants a [wireframe](wireframes.md#spec-work-and-project-runs)
     nobody approved yet — a session on the change reported
     `wireframe: true`, or the run's spec sets `"wireframe": true` — no
     queued ticket starts but those marked **Start now**. The reason is on
     the run (`wireframe_gate`, "waiting on wireframe review: …") and in
     its events, checked each minute.
   - A ticket the label intake is working on is left to it. The intake, in
     turn, skips every ticket an active run owns.
   - A ticket carrying `<prefix>:running` that the run did not start is
     [claimed](#ticket-claims) elsewhere (another machine, or a session
     started by hand). It reads `elsewhere` with the reason `claimed
     elsewhere` and is followed by its state only; once the claim goes
     without the ticket being closed, it waits for its turn again.
   - A start is `task_start_work` in the run's repository, as an
     automation's start, with the run's agent and model and the
     `project-run-note` partial as the note (the project, its change, the
     goal, every note added so far). The start claims the ticket (label and
     a comment naming the run); a start refused for a claim leaves the
     ticket `elsewhere` rather than failed. An automation's start (the run's
     and the label intake's, `claim: "automation"` or `"keep"`) is all or
     nothing: it always launches an agent (the one asked for, else the
     default; none refuses it before anything is cut), a start that cannot
     bring its agent up takes back the worktree and branch it made, and a
     reply with no agent session fails the ticket at once with the reason.
     It works in the worktree an earlier start of the same ticket left —
     okena's worktree of the repository on the ticket's branch, such as one a
     failed attempt or a person's agentless start cut — unless a session is
     open in it, which refuses the start; a branch kept from a removed
     worktree is checked out again. A person's start is unchanged: "no
     agent" cuts the worktree only, and a branch already checked out is an
     error. The ticket's loop is then set on
     the goal, and the ticket moves to In Progress.
   - Every worker, QA agent and fix is nested under the run's **lead**
     (`agent_set_started_by`), so the run is one group in the Agents list:
     the lead with its workers.
4. **Runs QA last.** When every build ticket is done or skipped, the Verify
   ticket's agent starts with the `project-verify` flow as its brief. The
   Verify ticket is the run's own: its start neither checks nor claims it
   (`claim: "keep"`). The run also starts a test environment for that
   session.
   - The agent tests the base branch with the test-plan tools, files a fix
     ticket under the Verify ticket for each failure, and records a verdict
     (`okena_test_run_finish`).
   - **Passed** ends the run as done.
   - **Failed** waits for the agent's fix tickets, which the run dispatches.
     When none comes within two minutes, the run files one itself with the
     failed steps. Once the fixes are done, the QA session is told to test
     again (`project-verify-again`), or a new one starts when it was closed.
   - After `max_qa_rounds` failed rounds the run fails. A QA session that
     ends with no verdict stops QA until **Retry QA**.
5. With no Verify ticket, the run is done when every build ticket is.

Controls (`ActionRequest::ProjectRunControl { run_id, control }`):

| Control | Effect |
|---|---|
| `pause` / `resume` | Stop or go on starting tickets. Running agents carry on. Resume also reopens a stopped or failed run. |
| `stop` | End the run. Its agents and loops are left as they are; its lead is told to summarise and stays open. |
| `set_parallel` | Change how many work at once (1–12). |
| `retry` / `skip` / `start_now` | Per ticket: start a failed one again with a new agent (no limit on attempts; it works in the worktree a failed attempt left), leave one out (it unblocks what it blocks), or start one now. |
| `note` | A line every worker started from now on is told. |
| `message` | Send text to the agent on a ticket (`agent_send_instruction`). |
| `retry_qa` | Run QA again after it stopped or gave up, with one more round when the limit was reached. |

`ActionRequest::ProjectRunStatus { group_id }` lists the runs, active first,
from a snapshot the loop publishes on every save, so it answers at once even
while a minute is busy. `okena automations status --json` shows them under
`runs`.

## CLI

- `okena automations status [--json]`: each job with its next run, last outcome and any config problem, then the intake's tickets, auto-approve and Slack.
- `okena automations run <job>`: fire a job now.
- `okena automations intake [--dry-run]`: run an intake round now.
- `okena automations approve [--dry-run]`: run an auto-approve pass now. With `--dry-run` each PR says `would_approve` or why not, and nothing is approved.
- `okena project loop <session> [--goal reviewed|merged|on|off]`: loop a session, change its goal or stop it. Without `--goal` it shows the session's loops.
- `okena orchestrator [open]`: start this machine's orchestrator, or find the open one; prints its session's id.
- `okena orchestrator status [--json]`: whether it is on, its mode, its session and the pending wakes.

Configuration is `okena settings set automations.<key> <json>`. Arrays are
replaced whole, so set `automations.jobs` as the full list.
