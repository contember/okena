# Okena on a devbox

How someone starts using okena on an always-on Linux box. The daemon runs on
the box and owns the agents, worktrees, schedules and task intake; the web
client, the desktop and the phone only show it, so work goes on while the
laptop sleeps.

There are three parts: the daemon runs, a client reaches it, and the person's
work environment is set up on it. The `setup-okena` skill does all three
through an interview.

## The short way: `/setup-okena`

On the box, or on a laptop that can `ssh` to it:

```bash
okena skill install     # writes ~/.claude/skills/okena and ~/.claude/skills/setup-okena
claude                  # then type /setup-okena
```

The skill is shipped inside the `okena` binary
(`crates/okena-cli/src/setup_skill.md`), so it matches the build that installed
it. `okena skill install setup-okena` installs only this one, `--project` writes
it under `./.claude/skills/`, and `okena skill show setup-okena` prints it.

What it does, each step checking first and changing only what is missing:

1. **Finds out where it is:** on the box, or on a laptop with the box over SSH.
   It reads what is there: the daemon, the persistent disk, and the
   [setup checklist](#setup-checklist) (`okena setup status`) for GitHub, git
   identity, the agent CLI, projects, the task tracker, Slack, automations and
   a cmd-twr config.
2. **Gets the daemon running** on the box.
3. **Connects the clients** the person wants: web, desktop or both.
4. **Asks for the team's [setup file](#setup-file)** and, when there is one,
   shows its plan and applies it. Then it **interviews** the person only for
   what is left: repositories, the agent and its permission mode, the task
   tracker and intake, PR loops and auto-approve, schedules, Slack, what a
   fresh worktree of each repository needs, and which cmd-twr automations
   okena should take over.
5. **Applies** the answers with the `okena` CLI on the box.
6. **Proves it:** one agent session, one worktree with its setup and hook,
   `okena automations status`, and `okena setup status` exiting 0. It offers
   `okena setup export` at the end, so the next teammate has a setup file.

It never takes an API key or token through the conversation (the person enters
those in a client's Settings or runs one command themselves), and it does not
restart a running daemon without asking.

## Setup checklist

The daemon answers what is set up on its machine and what is left with one
action, `machine_setup_status`. The CLI, the `setup-okena` skill and any client
read the same rows.

```bash
okena setup status          # id<TAB>state<TAB>detail<TAB>hint, one line per row
okena setup status --json   # the daemon's reply
```

It exits 0 when no row is `todo` or `error`, else 1, so a script can loop on
it. The reply is `{"rows": [{"id", "title", "state", "detail", "hint"}]}`.
`detail` is one line of what was found and never a secret's value; `hint` is
the one thing to do next, a command or a place in Settings, and is empty when
the row is `done`.

| State | Meaning |
|---|---|
| `done` | nothing left to do |
| `todo` | the person has to do what the hint says |
| `error` | what the check needs is not installed, or the check could not be made |
| `optional` | not set up, and okena works without it |

The rows, in order:

| Row | `done` when | Otherwise |
|---|---|---|
| `github` | `gh auth status` succeeds; the detail names the login | `todo` when not logged in; `error` when `gh` is not installed or does not answer in time |
| `git_identity` | global `user.name` and `user.email` are set | `todo`, naming the missing one; `error` without `git` |
| `agent` | the agent CLI of `harness.agent_command` (`claude` when unset) is installed and, for `claude`, logged in | `todo` when `claude` has no credentials; `error` when the CLI is not installed |
| `projects` | the daemon has at least one project that is not a worktree, not counting the home directory a new profile starts with; the detail is the count | `todo` |
| `tasks` | a task connection is signed in | `todo` when a connection has no credential; `optional` when there is none |
| `slack` | the bot token secret is set and `automations.slack` has a `channel` or `dm_user` | `todo` when only one of the two is there; `optional` when neither |
| `automations` | `automations.enabled` with at least one job, the intake or auto-approve; the detail counts the jobs and says whether intake, auto-approve and loops are on | `optional`: switched off, or on with none of the three (the switch and the loops are on in a new profile) |
| `secrets` | the row is there only when some project's effective [worktree setup](worktrees.md#secret-files) names `secret_files`. `done` when the `onepassword_token` secret is set and a provider is found (the `op` CLI, or a Python with the 1Password SDK); the detail counts the projects and names the provider | `todo`: without the token, the hint is the `automations_set_secret` command to run yourself; with the token but no provider, how to install one |
| `cmd_twr` | the row is there only on a box with a cmd-twr config. `done` once `okena import cmd-twr` was applied and left no step `failed` or `blocked` (read from the import's marker); the detail says how many of cmd-twr's automations are still on beside okena's | `todo`, with the hint `okena import cmd-twr --dry-run`, or `okena import cmd-twr` after an import that left steps failed or blocked; `optional` once okena has a project and a signed-in task connection |

How each check is made:

- **`agent`.** The CLI is looked up on the daemon's `PATH`, then in
  `~/.local/bin`, `~/.claude/local`, `~/bin`, `/usr/local/bin` and
  `/opt/homebrew/bin`, since a daemon started at boot has not read the
  person's shell profile. `claude` counts as logged in when its credentials
  exist: `.credentials.json` in its config directory (`~/.claude`, or the one
  okena is configured with), or the macOS Keychain. An expired access token
  still counts, because `claude` renews it when it next runs. For any other
  agent only the install is checked, and the detail says its login was not.
- **`github`** runs `gh auth status`, which asks GitHub, with a 6 s limit.
  `gh` is found the way every other GitHub call finds it (`gh_path` in
  settings, `PATH`, the usual install directories).
- **`slack`** does not call Slack. Whether the token works is what the
  `automations_integrations` action answers.
- **`cmd_twr`** looks for `/data/.config/cmd-twr` (`OKENA_CMD_TWR_DIR` names
  another directory) and counts `projects/*.toml` in it.

The checks run off the daemon's command loop, `github` beside the others, so
the action answers within a few seconds even when GitHub does not.

### In the web client

The web client has a **Setup** page that shows these rows and finishes each
one from the browser. The **Setup** button at the top of the sidebar opens it
and counts the rows that are `todo` or `error`. On a visit where any row is,
the page opens by itself, until **Don't open by itself** is pressed; that is
remembered in the browser for that daemon's address.

The rows are read again after each action, with **Refresh**, every 30 s while
the page is open, and when the tab comes back; never in a hidden tab, and the
reads nobody asked for at most once per 15 s.

| Row | What its controls do |
|---|---|
| `github` | **Sign in** opens a terminal on the box, shown under the row, running `GH_PROMPT_DISABLED=1 gh auth login --hostname github.com --git-protocol https --web && gh auth setup-git`: `gh` prints a one-time code and the address to enter it at. The flags and the variable leave `gh` nothing to ask; its menus do not work in the web client's terminal. For another host, run the row's hint in a terminal outside the web client. Offered only while the row is `todo`: with `gh` missing there is nothing to sign in to. |
| `agent` | **Sign in** opens a terminal running the agent CLI (`claude`, or the program of `harness.agent_command`) at its own login. |
| `git_identity` | Name and email, applied by running `git config --global …` in a terminal the same way. |
| `projects` | A repository URL and an optional directory to clone into (`~/repos` when empty) send `clone_project`; the checkout is named after the repository. The daemon runs the clone in the background; the page shows git's progress line from the project's `creating_progress`, then that it finished, or that it failed when the daemon takes the project away again (its toast says why). A second field adds a directory that is already on the box (`add_project`). |
| `tasks` | Linear and its API key. The first Linear connection is used, added when there is none (`task_connection_add`), then the key is checked and stored by the daemon (`tasks_connect_api_key`). A key that is refused leaves the added connection, so the row then reads `todo` until a key is accepted. |
| `slack` | The bot token goes to `automations_set_secret`, after which `automations_integrations` says whether Slack accepts it. A DM user (member id or email) and a channel id are a `set_settings` patch on `automations.slack`. |
| `automations` | Four switches, each a `set_settings` patch: `automations.enabled`; the Linear intake (`automations.intake`: `enabled`, every team mapped to the project picked, `require_assigned_to_me`, and a `build` trigger when the intake has none); `automations.loops.enabled`; `automations.main_pull.enabled`. They show what `get_settings` says. |
| `secrets` | The 1Password service-account token, sent to `automations_set_secret` (`onepassword_token`). With the token set and no provider, the row's hint says what to install. Fetching the files stays `okena project worktree-setup <project> --sync-secrets`. |
| `cmd_twr` | **Preview import**, **Import** and **Switch these off in cmd-twr**; see [below](#import-from-cmd-twr). |

A terminal opens in the daemon's project with the shortest path that is not a
worktree or an agent session, which is the home directory a new profile starts
with. It is an ordinary terminal of that project and stays there when the page
is left. The command is sent once the page has attached to the terminal, and
the row is read again when the terminal closes. With no such project the page
shows the command to run instead of the button.

The API key, the bot token and the 1Password token are password fields that
are emptied when submitted. Each is sent in one request and kept nowhere in the page, and a
message from the daemon that repeats one is shown with it masked. Of
`get_settings` the page keeps the fields above and `harness.agent_command`,
nothing else.

Azure DevOps, a second connection of one tracker, auto-approve, jobs and the
rest of `automations` are set from the desktop's Settings, the CLI or a setup
file.

#### Applying a setup file from the page

**Setup file** in the page's header opens a panel for a team's
[setup file](#setup-file). The file is pasted or picked from the computer the
browser runs on, as YAML or JSON; the page turns it into JSON and the daemon
checks it, so a file the daemon refuses shows the daemon's own words.

- **Preview** sends `machine_setup_apply` with `dry_run: true` and lists the
  [plan](#the-plan): each step's state, title and detail. The detail of a
  `blocked` or `failed` step is set apart, since it is what to do next.
- **Apply** is enabled only for the text that was previewed; any edit asks
  for a new preview. It sends the same file with `dry_run: false` and waits:
  one request that answers when the clones have ended, which can take
  minutes. The plan that comes back is what happened, and the rows are read
  again.
- **Export this machine's setup** sends `machine_setup_export` and shows the
  answer as YAML, to copy or to download as `okena-setup.yaml`. It holds no
  keys or tokens and is meant for teammates.

Closing the panel drops the text, the plan and the export; nothing of a
pasted file is kept in the page or the browser.

#### The cmd-twr row

The `cmd_twr` row sends `machine_import` with `source: "cmd-twr"` and shows
the answer as the same kind of plan ([Import from cmd-twr](#import-from-cmd-twr)
says what is in it).

- **Preview import**: `dry_run: true`. Changes nothing.
- **Import**, after a preview: `dry_run: false`, `disable_source: false`. It
  changes okena only.
- **Switch these off in cmd-twr**: `disable_source: true`. Offered only when
  the import's answer still has steps that are `todo`, which are listed with
  their detail. Until it is pressed both tools act on the same tickets and
  pull requests. Which steps those are is the daemon's word: the page goes by
  their state, not by their id or kind.

A daemon that does not know `machine_import` cannot read the request (HTTP
422); the row then says that this daemon cannot import yet.

## Setup file

A team's machines have most of their setup in common: the same repositories,
the same agent and tracker, the same automations. A **setup file** is that
common part as one YAML document. A team keeps it in a repository or passes it
around, and a new person applies it and then enters only their own keys.

```bash
okena setup apply team.yaml --dry-run   # the plan; changes nothing
okena setup apply team.yaml             # do it
okena setup export -o team.yaml         # this machine's setup, for the next person
```

A setup file is data. It holds no key or token, nothing in it runs a command
when it is applied, and it has no `hooks`: a file with a `hooks` key, a key
okena does not know, or a key named like a credential (`token`, `secret`,
`password`, `api_key`) is refused whole. A job under `automations.jobs` may
still run a command later, as that job, on its trigger; read the plan before
applying a file from someone else.

### Format

```yaml
version: 1

# Where clones go. Left out, the machine decides: /data/repos when /data
# exists and is writable, else ~/repos.
repos_dir: ~/code

repositories:
  - url: git@example.com:acme/app.git
    worktree_setup:              # set on the project; leave it out when the
      copy: [".env"]             # repository's own okena.yaml carries it
      ports:
        - name: web
          env: PORT
  - url: https://example.com/acme/handbook.git
    name: Handbook               # the project's name; default: the folder's
    dir: handbook-main           # the folder under repos_dir; default: git's

agent:
  command: claude                # harness.agent_command
  permission_mode: auto          # harness.agents.claude.permission_mode
  model: sonnet                  # --model, in harness.agents.<agent>.extra_args

tasks:
  provider: linear               # a connection of this kind, not signed in

automations:                     # a patch for settings.automations
  enabled: true
  intake:
    enabled: true
    label_prefix: okena
    require_assigned_to_me: true
    projects: { ACME: app }
    triggers:
      - name: build
  auto_approve:
    enabled: true
    authors: [bob, carol]
  loops:
    enabled: true
    default_goal: reviewed
    merge:
      method: squash
      reviewers: ["{github_login}"]
  main_pull:
    enabled: true
  slack:
    dm_user: "{git_email}"
  jobs:
    - name: Morning brief
      project: app
      trigger: { kind: schedule, cron: "30 8 * * mon-fri", timezone: Europe/Amsterdam }
      run: { kind: prompt, prompt: "{>morning-brief}" }
      on_conflict: restart
```

| Key | Meaning |
|---|---|
| `version` | `1`. Required |
| `repos_dir` | Folder the clones go into; `~` is the home directory of the machine |
| `repositories[].url` | `https://`, `ssh://`, `user@host:path`, `file://` or an absolute path on the machine (a mirror on its disk). Refused: `http://` and `git://`, a URL with a user, token or password in it, a relative path, and git's remote helpers (`ext::…`), which run a command |
| `repositories[].name`, `.dir` | The project's name and the checkout's folder name (one name, no `/`) |
| `repositories[].worktree_setup` | A [worktree setup](worktrees.md#worktree-setup), set on the project |
| `agent` | `command` is one program without arguments. `permission_mode` is Claude Code's and is skipped for another agent. `model` goes into the agent's `extra_args` as `--model <model>`, for `claude`, `codex` and `copilot`; for `opencode` it is `harness.agents.opencode.model` |
| `tasks.provider` | The tracker the team uses. Applying adds a connection of that kind when there is none; the person signs it in |
| `automations` | Any key of [`settings.automations`](automations.md). Checked against the settings it would become: a key the settings do not have, or a value they refuse, fails the whole file. `null` is refused |

**Per-person values.** A string under `automations` may carry `{github_login}`
(from the machine's `gh`), `{git_email}` and `{git_name}` (git's global
`user.email` and `user.name`). A placeholder the machine has no value for
blocks that step, with the reason; it is never written to the settings as
`{…}`. `{{` and `}}` are literal braces. Any other `{name}` is left as written,
so a job's own `{project}` or `{>partial}` needs no escaping.

### The plan

Applying turns the file into steps, in this order: each repository and its
worktree setup, the agent settings, the tracker, each `automations` key, each
job. `--dry-run` computes them and changes nothing.

| State | Meaning |
|---|---|
| `todo` | applying will do it (only a dry run ends with these) |
| `done` | the machine already has it, or applying did it |
| `blocked` | it cannot be done until the person does what the detail says |
| `failed` | applying tried and it did not work; the detail is the error |
| `skipped` | not done and nothing to do about it; the detail says why |

`okena setup apply` prints one `state<TAB>kind<TAB>title<TAB>detail` line per
step and exits 1 when a step is `failed` or `blocked`; `--json` prints the
reply, `{"steps": [{"id", "kind", "title", "detail", "state"}]}`. A failed step
does not stop the ones after it. Applying twice changes nothing the second
time.

What counts as already there, and how a file meets what the machine has:

- **A repository** is `done` when a project is at its path, or when any project's
  `origin` is the same repository (`git@example.com:acme/app.git` and
  `https://example.com/acme/app` are the same). A checkout of it that is
  already at the path is added as a project instead of cloned. A path that
  holds something else blocks the step.
- **A setting** is `done` when it already reads that way. Otherwise the file's
  value wins and the detail says what it replaces.
- **Lists** are unioned: `auto_approve.authors` keeps the logins it has and
  gains the file's. Items with a `name` (intake triggers) are matched by name
  and the file's fields merged into them.
- **Jobs** go by `name`: one the machine lacks is added, one of the same name
  is replaced only when it differs, and a job the file does not mention is
  never removed.

The file is read on the machine the command runs on and sent to the daemon as
JSON (`machine_setup_apply`, `{file, dry_run}`). The source is a path, `-` for
standard input, an `https://` URL (`http://` is refused), or
`gh:<owner>/<repo>/<path>[@ref]`, which is fetched with the machine's `gh` and
so reaches a private repository with the login it already has.

One apply is one request, and it waits for its clones: nine minutes for all of
them together. A clone still running then goes on in the daemon and its step
ends `failed` saying so; apply again to wait for it.

### Export

`okena setup export` (`machine_setup_export`) writes a setup file from the
machine: its projects that have an `origin` another machine can clone (not
worktrees, agent sessions or paths on its own disk) with their own worktree
setup, the agent settings, the kind of its first task connection, and the
automations that differ from a new profile's. No credential is read to make
it. A user or token inside an `https://` origin is dropped, `slack.dm_user`
becomes `{git_email}`, a value equal to the person's GitHub login or git name
becomes `{github_login}` or `{git_name}`, their email becomes `{git_email}`
wherever it appears (their name too, when it is more than one word), and a
job's project is written by name. Read the file
before sharing it: a prompt may still say something only its author should
see.

## Import from cmd-twr

`okena import cmd-twr [--dry-run] [--disable-source] [--json]`
(`machine_import {source: "cmd-twr", dry_run, disable_source}`) brings a
cmd-twr installation on the daemon's machine into okena: its projects,
worktrees, in-flight Claude conversations, keys and automations. It replies a
plan like `machine_setup_apply` and prints one `state<TAB>kind<TAB>title<TAB>detail`
line per step; it exits 1 when a step is `failed` or `blocked`. Run it with
`--dry-run` first: that only reads, and writes nothing anywhere, neither in
okena nor in cmd-twr.

It reads `/data/.config/cmd-twr` (`OKENA_CMD_TWR_DIR` names another) and each
project's worktrees under its `[worktree] base_dir` (`OKENA_CMD_TWR_WORKTREES_DIR`
names one directory for all, as `<dir>/<project>/<branch>`). Missing files are
nothing to import; unknown keys are ignored. A file that does not parse fails
only its own step, which names the file and the line; the parser's own message
is not repeated, since it may quote a key.

What becomes of what (the daemon's `machines/import_cmd_twr.rs`):

| cmd-twr | okena |
|---|---|
| `projects/<name>.toml` with `main_repo` | a [setup file](#setup-file) repository with `repos_dir` and `dir` naming the existing checkout, so it is added, never cloned. A checkout without an `origin` a setup file takes (none, a path, a token in it), or a second checkout of one repository, is added by its path (`AddProject`) |
| `[worktree] copy_files`, `symlink`, `hardlink`; `[[project.secret_files]]`; services with `auto_port` | the repository's `worktree_setup`: `copy`, `symlink`, `hardlink`, `secret_files` (a mapping without `field` reads `notesPlain`), one port per service under its `port_env`. A second service with the same variable is `skipped`; cmd-twr's cross-service variables are not imported |
| each checkout under `<base_dir>/<project>/` | added under its project (`AddProject` with `nest_worktree`) |
| its `.twr.json` `claude_session_id` | a closed agent session holding that conversation (`agent_adopt_session`), linked to `issue_identifier`'s Linear task when `issue_id` is recorded too. Nothing is started: reopening it in okena resumes the conversation (`claude --resume <id>`), once cmd-twr's session is stopped. `skipped` when Claude has no transcript of it on this machine. Every session step also gives the `claude --resume` command to run by hand |
| `[linear] api_key` (the active project's first; `linear_api_key` in `config.toml` for an old install) | the Linear task connection, signed in with `tasks_connect_api_key`, which checks the key with Linear first. Other projects' keys and `extra_api_keys` are `skipped` |
| `[slack] bot_token`, `dm_user_id` / `dm_user_email`, `channel_id` | the secret `slack_bot_token`; `automations.slack.dm_user` / `channel` |
| `onepassword_token` | the secret `onepassword_token` |
| `auto_approve_prs_enabled`, `auto_approve_prs_authors` | `automations.auto_approve`. Without an authors list cmd-twr approves for its built-in one, which okena does not know: `skipped` |
| `[linear_intake]` of every project | `automations.intake`, keeping cmd-twr's `label_prefix` so labelled tickets keep working; teams (else `[linear] default_team`) map to their project; triggers `build` and `build-n-merge` (loop to merged). `analyze` and `default_model` / `extra` are `skipped` |
| the active project's `[loops]` and `[loops.merge]`; every project's `reviewers` | `automations.loops` (`enabled`, `default_goal`, `merge.method`, `remind_minutes`, `escalate_minutes`, `wait_for_ci_before_review`, `reviewers`). A project without `reviewers` uses cmd-twr's built-in list: `skipped` |
| `crons.json` | `automations.jobs`: `schedule` and `github_workflow` triggers, `prompt` / `skill` / `command` runs, `on_conflict`, `cli`, `model`, `notify_slack`, `append_prompt`. `effort` and a skill's `workflow_name` are `skipped`; a job with nothing to run is `skipped` |
| `tower.json` `mode` | `automations.orchestrator.mode` (and `project` from `home_project`) |
| `fable_limit_fallback` | `automations.fable_fallback` |
| the active project's `auto_pull_enabled` / `auto_pull_minutes` | `automations.main_pull` for that project |
| the active project's `default_cli` | `agent.command` when it is `claude` or `codex` |
| Plain and Sentry triage, HubSpot, Google Workspace, environments, service commands, docs services, the bootstrap script, IDEs, the Slack bridge, the Linear support team, the port pool, the OAuth relay and ngrok services, push devices, deploy watches, session titles | `skipped`, each with a one-line reason |

No key or token is ever in a step, a log line, a reply or an error: a value
read from cmd-twr only goes to the store that keeps it, and every step's text
has those values cut out before it leaves.

### Switching cmd-twr off

Without `--disable-source` cmd-twr keeps running beside okena: the plan's
`cmd_twr.still_on` step says that both act on the same tickets and pull
requests, and one `todo` step per automation says how it would be switched
off. With `--disable-source` each automation is switched off only when its
okena step ended `done` (else it is `skipped`, "left on"), and only after
cmd-twr's config directory was copied to `<dir>.okena-backup-<timestamp>`
beside it (mode 0700; it holds cmd-twr's keys, so delete it when done).
cmd-twr's own local API is used where it has an endpoint and answers
(`http://127.0.0.1:<[server] port>`, or `OKENA_CMD_TWR_URL`):

| Automation | Through | Else |
|---|---|---|
| auto-approve | `PUT /api/settings/config` | `auto_approve_prs_enabled = false` in `config.toml` |
| Linear intake (active project) | `PUT /api/linear-intake/schedule` | `[linear_intake] enabled = false` in the project's file |
| Linear intake (other projects), loops | – | `[linear_intake] enabled` / `[loops] enabled = false` |
| main pull | `PUT /api/settings/config` | `[project] auto_pull_enabled = false` |
| orchestrator | `PUT /api/tower/mode` to `observe` | `mode` in `tower.json` |
| a job | `PATCH /api/crons/<id>` | `enabled = false` for the job in `crons.json` |

A TOML file is edited in place, keeping its comments. Each step says what
changed and how to undo it: switch it on again in cmd-twr, or copy the file
back from the backup and restart cmd-twr. A key cmd-twr reads only at start
(loops, intake of another project) says so.

### Running it again

It is idempotent. What okena already has is `done`; keys already set in
okena are kept, not overwritten. `<profile>/import_cmd_twr.json` (okena's
profile, never cmd-twr's directory) records when it was applied, how many
steps ended `failed` or `blocked`, how many cmd-twr automations are still on
and what was switched off, so a second run does not read cmd-twr's
switched-off keys as the person's choice. The `cmd_twr` checklist row reads
it: `done` after an import that left nothing failed or blocked.

## By hand

### 1. The daemon

- **A cmd-twr devbox.** The image ships `okena-daemon` and `okena` in
  `/usr/local/bin` and starts the daemon on boot once `/data/.config/okena`
  exists (or with `OKENA_DAEMON=1`; `OKENA_DAEMON=0` keeps it off). Opt in and
  start it without waiting for a restart:
  ```bash
  mkdir -p /data/.config/okena /data/okena
  tmux new-session -d -s okena-daemon \
    "OKENA_REMOTE_PORT=44100 exec okena-daemon >>/data/okena/daemon.log 2>&1"
  ```
  It listens on loopback port 44100 and keeps its state under
  `/data/.config/okena`.
- **Any other Linux box.** Joining it from the desktop installs and starts the
  daemon; see [Machines over SSH](remote.md#machines-over-ssh).

`okena health --port` on the box prints the port once the daemon answers.

### 2. A client

- **Web.** On a cmd-twr devbox, the **okena** button at the foot of cmd-twr's
  sidebar opens the web client already paired. Elsewhere, `okena pair` on the
  box prints a single-use code that lasts a minute; open
  `http://<host>:<port>/#pair=<code>`. On a tailnet use the short MagicDNS name
  (`devbox-<name>-code`): `*.ts.net` names are forced to https by browsers, and
  the daemon speaks plain http there.
- **Desktop.** Install it from the repository's releases, then **Add
  machine** in the sidebar's REMOTE section, or
  `okena machine join root@devbox-<name>-code --direct`. A box that already
  runs the daemon is attached to: nothing is built, it only pairs
  ([remote.md](remote.md#machines-over-ssh)).

### 3. The work environment

All on the box, with the `okena` CLI there or from a client's Settings with the
box picked.

| What | How |
|---|---|
| Everything the team shares | `okena setup apply <file>` with the team's [setup file](#setup-file); the rows below are what it does not cover, or what to do without one |
| GitHub | `gh auth login`, `gh auth setup-git`; okena uses `gh`'s login and stores none of its own |
| Agent CLI | log in once (`claude`), and start it once in each repository to answer its trust question |
| Repositories | `okena project clone <url> --into <dir>` or `okena project add <path>` |
| Agent defaults | `okena settings set harness.agent_command claude`, `harness.agents.claude.permission_mode` ([configuration.md](configuration.md)) |
| Task tracker | Settings → Tasks, or the `tasks_connect_api_key` action |
| Automations | `okena settings set automations.<key> <json>`: intake, auto-approve, loops, jobs, `main_pull`, Slack ([automations.md](automations.md)) |
| Slack token | Settings → Automations, or the `automations_set_secret` action |
| Secret files | `secret_files` in the worktree setup, the 1Password service-account token set by the person with `automations_set_secret` (`onepassword_token`), then `okena project worktree-setup <project> --sync-secrets` ([worktrees.md](worktrees.md#secret-files)) |
| Worktree setup | `worktree_setup:` in the repository's `okena.yaml`, or `okena project worktree-setup <project> --set '<json>'` for one project: files copied or linked from the main checkout and a port per worktree ([worktrees.md](worktrees.md#worktree-setup)). A script set as `hooks.on_worktree_create` for what that cannot express, such as installing dependencies ([hooks.md](hooks.md)) |
| Dev servers | `okena.yaml` in the repository ([services.md](services.md)) |

Coming from cmd-twr: whatever okena takes over (auto-approve, Linear intake,
loops, crons) has to be switched off in cmd-twr, or both act on the same
ticket or pull request. `okena import cmd-twr --disable-source` does it
([Import from cmd-twr](#import-from-cmd-twr)).
