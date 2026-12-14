---
name: setup-okena
description: Set up Okena on a devbox or other always-on Linux box and the person's work environment on it, through an interview - the daemon, the web and desktop clients, GitHub and agent logins, repositories, the task tracker, automations and per-repository worktree setup. Use when someone says "set up okena", "get me started with okena", "move me to okena", "connect my devbox", or runs /setup-okena.
---

# Set up Okena

Okena runs as a daemon on a box that stays on (a devbox) and as clients that
only show it: the web client, the desktop app, the phone. Agents, worktrees,
schedules and the task intake live in the daemon, so they keep going while the
laptop sleeps. Your job is to get this person from wherever they are to a
working setup, and to leave nothing half done without saying so.

How to work:

- **Check before you change.** Every step starts with a check; do only what is
  missing. Running this skill twice must change nothing the second time.
- **Ask, do not guess.** Use the question tool for the interview (step 4), a
  few questions at a time, with what you found as the options. Never invent a
  repository, a team key or a colleague's GitHub login.
- **Secrets stay out of the conversation.** Never ask the person to paste an
  API key or token to you. They enter it in the web or desktop client's
  Settings, or run the one command you give them in their own shell.
- **Never restart a running daemon without asking.** The tmux session
  `okena-daemon` may be holding live agent sessions.
- Run `okena <command> --help` when a flag is in doubt, and `okena skill show`
  for the CLI reference.

## 1. Where are you?

Find out which of these you are in. They decide how every later command runs.

| You are | How to tell | Commands for the box run |
|---|---|---|
| **On the box** | Linux, and `command -v okena-daemon` or `okena health` answers | directly |
| **On the laptop** | macOS or a desktop, the box is elsewhere | as `ssh <destination> '<command>'` |

On the laptop, ask for the box's SSH destination. A cmd-twr devbox is
`root@devbox-<name>-code` over Tailscale SSH. The desktop's CLI on macOS is
`/Applications/Okena.app/Contents/MacOS/okena` when `okena` is not on `PATH`.

Then read the box: `uname -sm`, `okena-daemon --version`, `okena health --port`
and which directory is the persistent disk (`/data` on a cmd-twr devbox, else
`$HOME`). Once the daemon answers, start from its checklist:

```bash
okena setup status
```

One line per row, `id<TAB>state<TAB>detail<TAB>hint`: `github`, `git_identity`,
`agent`, `projects`, `tasks`, `slack`, `automations`, and `cmd_twr` on a box
that has a cmd-twr config. `done` needs nothing; `todo` and `error` are yours
to clear, and the hint names the next step; `optional` is for the interview to
decide. It exits 0 when no row is `todo` or `error`. Where the daemon does not
run yet (step 2 comes first) or is too old to know the command, check by hand:
`gh auth status`, `git config --global user.name`, whether `claude` (or the
agent CLI they use) is installed and logged in, and whether
`/data/.config/cmd-twr` exists. Tell the person what you found in a short list.

## 2. The daemon runs on the box

`okena health --port` printing a port means it runs. Skip to step 3.

Otherwise:

- **A cmd-twr devbox** (the image ships `okena-daemon` and `okena` in
  `/usr/local/bin`): opt in once, then start it the way the image does on boot.
  ```bash
  mkdir -p /data/.config/okena /data/okena
  tmux new-session -d -s okena-daemon \
    "OKENA_REMOTE_PORT=44100 exec okena-daemon >>/data/okena/daemon.log 2>&1"
  ```
  From then on the container starts it on every boot. If `okena-daemon` is
  missing, the box runs an old image: the person updates the devbox first.
- **Any other Linux box:** run the join from the laptop (step 3, desktop). It
  installs the daemon into `~/.okena`, starts it and pairs.

Check again with `okena health --port`, and read the end of the log if it does
not answer.

## 3. The clients reach it

Ask which clients they want. Most people want both.

- **Web**, nothing to install:
  - On a cmd-twr devbox, the **okena** button at the foot of cmd-twr's sidebar
    opens the web client already paired.
  - Anywhere else: run `okena pair` on the box and give them
    `http://<host>:<port>/#pair=<code>`. The code is single use and lasts a
    minute, so make it when they are ready to click. Use a host name their
    browser resolves and reaches over plain http (on a tailnet the short
    MagicDNS name, never the `*.ts.net` one, which browsers force to https).
- **Desktop:** they install it from the releases page of the repository their
  team builds okena from, then join the box:
  - In the app: sidebar → REMOTE → **Add machine**; destination as above;
    reach **Directly (tailnet)** for a box on a tailnet, else **SSH tunnel**.
  - Or from a laptop shell: `okena machine join <destination> --direct`
    (drop `--direct` for a tunnel). On a box that already runs the daemon this
    builds nothing and only pairs.
  - `okena machine ls` shows it. A machine joined from the CLI appears in the
    desktop when it next starts.

Do not run a join against a box whose daemon runs from an install under
`~/.okena` at another version without asking first: the join restarts that
daemon.

## 4. The team's setup file, then the interview

**Ask first: does your team have an okena setup file?** It is one YAML
document a teammate exported, with the team's repositories, agent settings,
task tracker and automations, and no keys. It may be a file they were sent, an
`https://` URL, or a file in a repository: `gh:<owner>/<repo>/<path>[@ref]` is
fetched with the box's own `gh` login, so a private repository works once
`gh auth status` passes.

When there is one, on the box:

```bash
okena setup apply <file> --dry-run
```

One line per step, `state<TAB>kind<TAB>title<TAB>detail`. Show the person the
plan as a short list: what will be cloned and where, which settings change and
what each replaces, which jobs are added. Say plainly what any job with a
`command` run would execute later. Get a yes, then:

```bash
okena setup apply <file>
```

- `done` needs nothing. Applying twice changes nothing the second time.
- `blocked` needs the person: the detail says what (`gh auth login` for
  `{github_login}`, `git config --global user.email` for `{git_email}`, a
  folder in the way of a clone). Clear it and apply again.
- `failed` is an error: read the detail, fix the cause, apply again. A clone
  that is still running after nine minutes is reported this way and goes on
  in the background.
- `skipped` is something the file asks for that this box cannot have.

A setup file never holds a key and never signs anything in. After applying,
the person still enters their own: the tracker's key (Settings → Tasks), the
Slack bot token, the agent's login. `okena setup status` lists them.

Then interview **only for what is left**: what the file did not cover, what
ended `blocked` or `skipped`, and what is this person's own (which
repositories beyond the team's, their notifications, the worktree hook).
Without a setup file, interview for all of it.

Ask in this order, skip what the checks or the setup file already
answered, and offer what you found as options (their `gh repo list`, the
repositories already under the persistent disk, the teams their tracker shows).

1. **Repositories.** Which repositories do they work on here? Where should
   clones go (default `<persistent disk>/repos`)?
2. **Agent.** Which agent CLI (`claude` by default), and how much may it do
   unattended? The permission mode is `manual`, `acceptEdits`, `auto`, `plan`,
   `dontAsk` or `bypassPermissions`. For a box that runs agents with nobody
   watching, `auto` keeps runs from stalling on a prompt; say that, and let them
   choose.
3. **Tasks.** Do they use Linear (or another tracker okena connects to)?
   Should tickets start agents by themselves when labelled (the intake)? Which
   team goes to which repository? Only tickets assigned to them?
4. **Pull requests.** Should a session's PR be looped until reviewed or
   merged? Who reviews? Should PRs from named colleagues be approved
   automatically once their checks pass?
5. **Schedules.** Anything that should run on a clock or after CI: a morning
   brief, a diagnosis of failed runs on `main`, a QA pass after a release?
6. **Notifications.** Slack, as a DM to them or to a channel? Which events?
7. **Per-repository setup.** What does a fresh worktree of each repository need
   before an agent can work in it: dependencies, env files copied from the main
   checkout, ports? Which dev servers should okena run as services? Read the
   repository's README and `CLAUDE.md` first, and propose an answer.
8. **Moving from cmd-twr** (only when `/data/.config/cmd-twr` exists). Run
   `okena import cmd-twr --dry-run` and show the plan grouped by state: what
   will be added (projects, worktrees, conversations as closed sessions),
   which keys will be stored (the plan names where each comes from, never
   its value), which automations okena takes over, and what is `skipped` and
   why. Ask whether to import it. Whatever okena takes over must later be
   switched off there, or both will act on the same ticket or PR.

Read back what you are going to do as one short list and get a yes before
step 5.

## 5. Apply

On the box, in this order. Each item names its check.

**Logins.** `gh auth status`; else `gh auth login` and `gh auth setup-git`.
`git config --global user.name` and `user.email`. The agent CLI: start it and
let the person finish the login in their browser. A login needs the person;
tell them exactly what to open, then wait.

**Repositories.** `okena ls` shows the projects there are. For each missing
one: `okena project clone <url> --into <dir>`, or `okena project add <path>`
for a checkout that exists. Start the agent once in each repository so its
"trust this folder" question is answered now, not in the first unattended run.

**Agent.**
```bash
okena settings set harness.agent_command claude
okena settings set harness.agents.claude.permission_mode auto
```

**Tasks.** The person connects the tracker in Settings → Tasks of a client
connected to the box, where the key is checked and stored on the box. From a
shell they can run this themselves instead, never through you:
```bash
okena action '{"action":"tasks_connect_api_key","provider":"linear","api_key":"<key>"}'
```
`okena action '{"action":"task_connections"}'` lists the connections.

**Automations.** Everything is under `automations` in the box's settings;
`okena settings show automations` reads it and `okena settings schema` lists
every key. Set a whole object at a time and keep what is already there: arrays
are replaced, so write `automations.jobs` as the full list.
```bash
okena settings set automations.enabled true
okena settings set automations.intake '{"enabled":true,"label_prefix":"okena","projects":{"<TEAM>":"<project>"},"require_assigned_to_me":true,"triggers":[{"name":"build"}]}'
okena settings set automations.auto_approve '{"enabled":true,"authors":["<login>"]}'
okena settings set automations.loops '{"enabled":true,"default_goal":"merged","merge":{"method":"squash","reviewers":["<login>"]}}'
okena settings set automations.main_pull '{"enabled":true}'
okena settings set automations.slack '{"dm_user":"<email>"}'
okena settings set automations.jobs '[{"name":"Morning brief","project":"<project>","trigger":{"kind":"schedule","cron":"30 8 * * mon-fri","timezone":"<IANA zone>"},"run":{"kind":"prompt","prompt":"<what to do>"},"on_conflict":"restart"}]'
```
A job's trigger is `schedule`, `github_runs` or `manual`; its run is a
`prompt`, a `skill` or a `command`. The intake needs its trigger label
(`okena:build`) to exist in the tracker: ask before creating a label in a
shared workspace. The Slack bot token is a secret: the person sets it in
Settings → Automations, or runs
`okena action '{"action":"automations_set_secret","name":"slack_bot_token","value":"<token>"}'`
themselves.

Prove each with its dry run before leaving it on:
`okena automations intake --dry-run`, `okena automations approve --dry-run`,
`okena automations status`, and
`okena action '{"action":"automations_integrations"}'` for whether GitHub, the
tracker and Slack answer.

**Per-repository setup.** Start with a `worktree_setup`: okena applies it to
every worktree it creates, before any hook runs. It covers files brought over
from the main checkout and a port per worktree:
```yaml
# okena.yaml at the repository root
worktree_setup:
  copy: [".env"]              # copied from the main checkout
  symlink: ["node_modules"]   # one link to the main checkout's
  hardlink: ["vendor/cache"]  # files linked one by one
  ports:
    - name: web
      env: PORT               # exported to the worktree's terminals, services and hooks
```
Paths are relative to the repository root. Commit `okena.yaml` when the team
wants everyone to get the setup. Otherwise set the same fields on the project
alone, which also overrides the file field by field:
```bash
okena project worktree-setup <project> --set '{"copy":[".env"],"ports":[{"name":"web","env":"PORT"}]}'
okena project worktree-setup <project>        # the effective setup and where each field comes from
```
Ports come from the `worktree_ports` setting (default 41000-49999); check the
person can reach that range from their laptop, or change it with
`okena settings set worktree_ports '{"start":<n>,"end":<n>}'`.
`okena project worktree-setup <worktree>` prints the ports a worktree got.

Env files that are not in git come from 1Password as `secret_files`: each
entry names an item whose field (the note body when `field` is empty) holds
one file's whole contents, and the path it is written to.
```yaml
worktree_setup:
  secret_files:
    - vault: <vault>
      item: <item>
      field: ""               # empty: the item's note body
      dest: apps/api/.env.local
  copy: ["apps/api/.env.local"]   # so worktrees get the main checkout's copy without a fetch
```
Fetching needs a 1Password **service-account token** with read access to that
vault. The person sets it themselves, in Settings where their client offers
it or in their own shell:
`okena action '{"action":"automations_set_secret","name":"onepassword_token","value":"<token>"}'`.
Never ask for the token, never take it through the conversation, and never
run that command for them with a real value: tell them the command and wait.
Then write the files into the main checkout and read the result:
```bash
okena project worktree-setup <project> --sync-secrets   # state, path, detail per file; exit 1 when one failed
okena setup status                                      # the `secrets` row: token and provider
```
A `skipped` line says what is missing: the token, or a provider (the `op`
CLI on `PATH`, else a Python with `onepassword-sdk`, named by
`okena settings set secrets.python <path>` when it is not the box's default).
Do not print or read back a fetched file's contents.

A hook is for what a setup cannot express: installing dependencies, running
migrations, generating files. It runs after the setup, with
`OKENA_PROJECT_PATH` (the worktree), `OKENA_BRANCH` and the setup's port
variables in its environment; the main checkout is the parent of
`git rev-parse --path-format=absolute --git-common-dir`. Write a script under the box's
okena config directory (`<config>/<repo>/on-worktree-create.sh`), make it safe
to run twice, then set it:
```bash
okena settings set hooks.on_worktree_create '<path to the script>'
```
That is the global hook: with more than one repository, have the script
branch on the repository, or set the hook per project in the project's
settings.

Dev servers go under `services:` in the same `okena.yaml` (`name`, `command`,
`cwd`, `env`, `auto_start`); a service reads its port from the variable the
setup exports. Keep the file out of git with `.git/info/exclude` unless the
team wants it committed.

Try it on a scratch worktree
(`okena worktree add <project> <branch> --new-branch --wait`) and look at the
result before leaving it.

**cmd-twr.** On a yes to the import, run `okena import cmd-twr` (without
`--disable-source`) and go through every line that is not `done`: a
`failed` or `blocked` step is yours to clear, a `skipped` one is the
person's to know about. Each imported conversation is a closed session:
tell them to stop it in cmd-twr, then reopen it in okena. Then ask
separately, and only then, whether to switch cmd-twr's automations off; on
a yes run `okena import cmd-twr --disable-source`, which backs up
`/data/.config/cmd-twr` first and switches off only what okena took over.
Read them each step's undo line. Never edit cmd-twr's files by hand.

## 6. Prove it and hand over

1. Start one agent session from a client on a small real question in one of
   the repositories, and see it answer.
2. Create one worktree and see its setup (files, ports) and the hook's result
   in it.
3. `okena automations status` shows every job with a next run and no config
   problem.
4. `okena setup status` exits 0. A row still `todo` or `error` is not done:
   clear it, or hand it to the person with its hint when it needs them (a
   login, a key). You are finished when it exits 0. The `cmd_twr` row is `done` once
   `okena import cmd-twr` was applied with no step `failed` or `blocked`.

Finish with three short lists: what is set up, what the person still has to do
themselves (logins, keys, a label), and what you left alone and why.

Then offer the next teammate a head start:

```bash
okena setup export --output okena-setup.yaml
```

It writes this box's repositories, agent settings, tracker and automations as
a setup file, with no keys and with what is personal (their email, their
GitHub login) replaced by placeholders. Have the person read it before they
share it or commit it to a team repository: a job's prompt may say something
only they should see. When the team already has a setup file, offer to
compare instead (`okena setup apply <team file> --dry-run` shows what this box
has that differs) and let them decide whether the team's file should change.
