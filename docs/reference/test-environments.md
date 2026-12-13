# Test environments

A **test environment** is a dev server of an agent session's checkout, started
so a person can try what the agent changed. Start one from the session panel's
**TEST ENVIRONMENT** section, or let the agent start it with
`okena_test_env_start` and hand you the link. It runs one of three ways:

- **On the machine:** the daemon that owns the checkout starts it. That is your
  Mac for a local project, and the devbox for one on a devbox daemon.
- **As a preview deployment:** the repository's own GitHub workflow builds it,
  and okena reads back the address.
- **Reported by an agent:** an agent that started a server itself hands okena
  its address with `okena_test_env_report`.

Every checkout gets its own ports, so agents in parallel worktrees never
collide. When okena does not know how a repository runs, it works it out with
a **detection session** of its own, never by asking the session's agent (see
[Detection](#detection)).

## Where the config comes from

First match wins, per checkout:

1. `test_env:` in the checkout's `okena.yaml`, when it has components or a
   preview.
2. The config okena's detection session proposed for the repository, kept in
   the profile's `test-envs/` folder (one YAML file per repository, keyed
   `github.com/<owner>/<name>` from `origin`, else the main checkout's path).
   It is the daemon's profile, so a devbox keeps its own.
3. A guess from a `package.json` (see [Detection](#detection)).

Nothing found: **Start** opens the detection session and starts the
environment once it is done.

## Which checkout

A session's environment runs in one of its checkouts. Those are the worktrees
of its tasks (the ones the panel lists under WORKTREES), or the session's own
directory when it has none. With several, the panel offers each one, and the
MCP tools take `checkout` (a project id or name).

## `test_env:` in okena.yaml

The key lives in the checkout's own `okena.yaml`, beside `services:` and
`worktree_setup:` ([services.md](services.md), [worktrees.md](worktrees.md)).
Okena reads it from the checkout, so a branch can change it.

```yaml
test_env:
  default_backend: dev          # local, or a name under backends
  vars:                         # the repository's own template variables
    vite_mode: ""
  backends:                     # shared backends a frontend can use
    dev:
      url: https://api.dev.example.com
    staging:
      url: https://api.staging.example.com
      env: { STAGE: staging }   # extra env for frontends and proxies
      vars: { vite_mode: "--mode staging" }
  components:
    - name: api
      role: backend             # runs only with the `local` backend
      cwd: backend
      command: uv run app.py
      port_env: PORT
    - name: web                 # role: frontend (default) runs in every mode
      cwd: frontend
      command: npm run dev -- --port {{port}} --strictPort {{vite_mode}}
      port_env: PORT
      env:
        VITE_API_URL: "{{backend_url}}"
  preview:
    label: preview
    url: https://pr-{{pr}}.preview.example.com
  agent_hint: "Run `make dev`; the frontend needs the backend on $API_PORT."
  requires:
    - label: Backend env
      modes: [local]            # empty: every mode on the machine
      file: backend/.env        # must exist, relative to the checkout
      hint: Copy it from the main checkout
    - label: uv
      program: uv               # must be on PATH
    - label: gcloud login
      modes: [local]
      command: gcloud auth application-default print-access-token
      hint: gcloud auth application-default login
```

`agent_hint` is passed to okena's detection session.

**Requirements** (`requires:`) say what a mode needs from the machine. Each has
a `label`, exactly one of `file`, `program` or `command`, an optional `hint`
(how to fix it), and `modes`: `local`, a shared backend's name or `preview`;
empty means every mode that runs on the machine (not `preview`). The daemon
checks them for each status: a file relative to the checkout, a program with
`command -v`, a command run in the checkout by the login shell, at most 8 s.
A program or command result is kept for a minute. The panel shows them as a
checklist under Start (✓ met, ✗ missing with its hint, ? could not tell). They
never stop a start.

| Component field | Meaning |
|-----------------|---------|
| `name` | Required. The service runs as `test-env: <name>` in the checkout's service list |
| `role` | `frontend` (default): runs in every mode and gets the link. `backend`: runs only with `local`. `proxy`: runs only with a shared backend (see below) |
| `command` | Required. Shell command, templated |
| `cwd` | Relative to the checkout (default `.`) |
| `port_env` | The variable the component's own port is exported as. Unset: no port and no link |
| `env` | Extra variables, values templated |
| `url` | The link, templated. Default `http://{{host}}:{{port}}` when the component has a port. Frontends and backends get a row in the panel; a proxy does not |
| `label` | The row's label. Default `Web` for a frontend, `API` for a backend |
| `description` | One line shown when the row is hovered |
| `health` | How okena tells it is up: an HTTP path (`/health`, `/`) asked of `127.0.0.1:<its port>`, up on any 2xx or 3xx, or `tcp` for an open port. Needs `port_env`. Unset: up while its process runs |

A shared backend may have a `description` too, shown when its chip is hovered.

**Modes.** The backend a start uses is `local` or a name under `backends`:

- `local` runs the frontends and the backends.
- A shared backend runs the frontends, plus any `proxy` components, with
  `{{backend_url}}` set to that backend's `url`.

The panel shows one segment per choice. `local` is offered when a backend
component exists, or when no shared backend does.

A **proxy** stands in for the backend on this machine. Use one when a frontend
can only reach a backend on localhost: a Vite dev server, for example, that
proxies `/api` to `localhost:$APP_PORT_BACKEND`. The proxy forwards to the
shared backend, and the frontend finds it at `{{backend_port}}`.

**Template variables** (`{{name}}`; shell `$VARS` pass through untouched):

| Variable | Value |
|----------|-------|
| `host` | Where a browser reaches this machine (setting `test_env.host`, default `localhost`) |
| `bind_host` | Where dev servers listen (setting `test_env.bind_host`, default `127.0.0.1`) |
| `port` / `port:<component>` | A component's port: its own, or another one's |
| `backend` | The backend in use (`local`, `dev`, …) |
| `backend_url` | The shared backend's `url`, or the local backend's link |
| `backend_port` | The port of the local backend or proxy |
| `checkout`, `branch`, `branch_slug` | The checkout's path, its branch, and the branch as a DNS label |
| `pr` | The branch's PR number (preview only) |
| anything in `vars` | The repository's own; a shared backend's `vars` override them |

An unknown variable is an error, so a typo shows instead of running a command
with a hole in it. An `okena.yaml` that does not parse is an error too; okena
does not fall back to detection. `local` cannot name a shared backend, and
`default_backend` must name a backend that exists.

## Ports

Each component with a `port_env` gets a port from the test environment range:
setting `test_env.ports`, else `47000`-`49999` while that lies inside
`worktree_ports` (default `41000`-`49999`), else the top quarter of
`worktree_ports`. The bottom of the worktree range is left to ports handed out
per worktree, okena's [worktree setup](worktrees.md#ports) ones and a
repository's own: a devbox setup might give backends `41000 + 10·n` and
frontends `42000 + 10·n`. A port is skipped while another project holds it or
something listens on it. It is kept on the checkout's row as
`test-env:<component>` and is the same on the next start; one kept from
outside the range is given again from it. It is free again once the worktree
is removed.

The component sees its port in its own `port_env`. Every terminal of the
checkout also sees it as `OKENA_TEST_ENV_PORT_<COMPONENT>`, so an agent can
find it. Two components may both listen on `$PORT`.

## Detection

**The guess.** With no config, okena looks for a JavaScript app with a `dev`
(else `start`) script, in `.`, `frontend`, `web`, `client`, `apps/web` and
`app`: the package manager comes from the lockfile (pnpm, yarn, bun, else
npm), Vite and Next.js are told the port and address on the command line, and
anything else gets `PORT`. It knows no backend, shared backend or health check,
so the panel offers **Re-detect** beside it.

**The detection session.** Start on a checkout okena has no config and no
guess for, **Detect only**, or **Re-detect** opens an agent session of okena's
own, `<repository> (test env)`, in the repository's main checkout. It is an
ordinary session in the sidebar that you can open and watch (the panel's
**Open session**), but it is not the session you were working with: nothing
is sent to that one's chat. One per repository: a second ask reuses the open
one. It is briefed by the `test-env-detect` flow, which a knowledge store can
override like any brief, and shown [the example config](#example). It:

1. reads how the project runs (README, agent docs and skills, scripts,
   compose files, env examples, dev-server config, CI and preview workflows);
2. calls `okena_test_env_propose` with the `test_env:` YAML. The daemon parses
   it, checks it ([below](#validation)) and plans every mode with stand-in
   ports. It answers with every problem at once, or keeps the config for the
   repository;
3. verifies each mode: `okena_test_env_start` with that backend,
   `okena_test_env_status` until every link's health is `up`, then
   `okena_test_env_stop`;
4. finishes with `okena_test_env_propose {done: true, verified, notes}`.

Every Start made while it worked waits for it (state **detecting**) and starts
when it says done; **Cancel** drops a waiting start. A waiting start does not
survive a daemon restart: Start again. A finished detection's session stays
open until you close it.

**Save to okena.yaml** writes the detected config into the main checkout's
`okena.yaml` as `test_env:`, keeping its other keys (not its comments). Commit
it to share it with the team; from then on it wins over the detected one.

### Validation

A proposal is refused, with every reason, when:

- it has no components and no preview;
- a component has no name or command, or two share a name;
- a `cwd` leaves the checkout or is not a directory of it;
- `health` is set without `port_env`, or is neither a `/path` nor `tcp`;
- `local` names a shared backend, or `default_backend` names none;
- a mode does not plan: a template names an unknown variable, or a port no
  component of that mode has;
- a mode has nothing to open (no frontend with a port or `url`);
- `preview` says neither how to ask for one nor where it is, or its `url` or
  `inputs` do not render.

## On a devbox

Links use `{{host}}`, so set the host on the devbox's daemon:

```bash
okena settings set test_env.host devbox-<name>-code
```

Its tailscaled forwards tailnet traffic to loopback, and the tailnet lets you
reach 40000-49999, so servers bound to `127.0.0.1` are reachable from the Mac.
Health checks always ask `127.0.0.1` on the daemon's machine.
When the host is not set, the desktop rewrites a `localhost` link of a remote
project to that connection's host. Agents still see `localhost` in the tool's
reply.

## Preview deployments

**Preview deployment** in the panel (or `target: preview` in the tool) asks
GitHub through the daemon machine's `gh`. That is one of:

- `preview.workflow`: `gh workflow run <workflow> --ref <branch>`, with
  `preview.inputs` as `-f key=value` (templated);
- `preview.label`: `gh pr edit <pr> --add-label <label>` on the branch's pull
  request. This needs a PR; without one the start fails and says so.

It then reads the address, first match wins:

1. The PR's comments. It takes the newest comment containing `comment_marker`,
   and in it the first `https://` link whose host contains `url_contains`. If
   that comment names the PR's head commit (7-character short SHA), the preview
   is **running**; otherwise it is **deploying** and the link is the earlier
   preview.
2. The branch's GitHub deployments in `environment` (a trailing `*` matches by
   prefix), using the newest successful status's `environment_url`.
3. `url`, templated, shown as "Preview (once deployed)".

**Refresh** re-reads the address without asking for another preview.
**Stop** only forgets a preview; tearing one down is the repository's business
(in the example, remove the `preview` label).

## The session panel

The **TEST ENVIRONMENT** section sits at the top of an open session's panel,
above its worktrees and pull requests. A small refresh icon beside its title
asks again, previews too. Otherwise the section asks the daemon every 3 s while
something runs, deploys or is being detected.

```
TEST ENVIRONMENT                                   ⟳
┌──────────────────────────────────────────────────┐
│ ● Dev server  This Mac · dev backend        Stop │
│ ● [Web] localhost:41001                    ↗  ⧉ │
└──────────────────────────────────────────────────┘
⟳ Detecting how to run webapp…            Open session
[+ Start another]
```

**Running environments**, one card each. A card's header has a status dot,
**Dev server** or **Preview**, where it runs (This Mac, the devbox's short
name, or Preview deployment) and which backend. It shows its state when that is
not simply running, and **Stop** (**Cancel** while it waits on detection).
Each address gets one row:

- a health dot: green when the address answers, red when it does not ("Not
  responding for 40s" on hover), blue while its environment is still
  starting, grey once the environment is gone or before the first probe;
- a role chip: the link's label when it is short (`Web`, `API`, `Storybook`),
  else its role's name, `Web` by default. An agent's long label goes to the
  tooltip;
- the address as `host:port`, the row's main part. When it is too long the
  middle is left out and the port kept;
- open and copy. A click anywhere on the row opens it. Hovering shows the
  description and the full address.

Any service that is not running, and the record's detail (in red when it
failed), follow the rows.

Under the cards, a line per checkout okena's detection session works on
(**Detecting how to run …** · **Open session**). Then one button,
**+ Start test environment** (**+ Start another** while one runs), which
opens the dialog below.

### In the floating summary

The compact session card shows the same section after its status and usage
lines, before its pull requests. It lists each running environment's
addresses as rows: a health dot, a role chip, the address, open and copy.
Which environment a row is, where it runs and its backend show on hover.
While nothing runs, a small **▶ Test environment** button opens the dialog.

### The Start dialog

```
┌ Start a test environment · UI Component library ✕ ┐
│ Backend                                            │
│ [ Local |  Dev  | Staging ]                        │
│ Where                                              │
│ [ This Mac | Preview deployment ]                  │
│ Web on this Mac, API calls forwarded to            │
│ dev.example.com                               │
│ [            Start dev server            ]         │
│ ✓ Node.js                                          │
│ ✗ Frontend env (frontend/.env)                     │
│     Copy it from the main checkout, …              │
│ Config: detected by okena · Re-detect ·            │
│ Save to okena.yaml · View                          │
└────────────────────────────────────────────────────┘
```

One section per checkout of the session, under the checkout's name when there
are several:

- **Backend**: a segmented choice of the config's modes (Local, Dev, Staging).
  Hover for a shared backend's description.
- **Where**: This Mac (or the devbox's name) or **Preview deployment**, when
  the config has a preview. Preview greys out Backend.
- One line on what the choice does, from the config: "Web on this Mac, API
  calls forwarded to app.dev.example.com", or for a preview "Adds the
  `preview` label to this branch's pull request; the link appears when the
  deploy finishes".
- One button saying what happens: **Start dev server**, **Deploy preview**,
  **Detect and start** when okena knows nothing, **Start when detected**
  while it detects (the dialog then also shows **Working out how to run …**
  with **Open session**). A start that fails says why above the checklist.
- The choice's requirements as a checklist; a missing one's hint copies on
  click. The detection session's notes follow as points.
- **Config**, one quiet line: where it is from (okena.yaml, detected by okena
  — hover for the modes it verified —, guessed from package.json, none yet),
  **Re-detect** (or **Detect**) unless the config is the repository's own,
  **Save to okena.yaml** for a detected config, and **View**, which shows the
  config read-only with the file it is kept in.

The dialog closes when a start goes through; the new environment then shows in
the panel. Escape, ✕ or a click outside closes it too. It opens through
`ProjectOverlayKind::TestEnvStart` on the session's own daemon.

An older daemon on the other machine shows one line saying so, in the panel and
the dialog, and nothing else.

States:

A card's state is worked out from more than its saved record
(`okena_core::test_env::liveness`): okena's own environment is running only
while every service runs and every address answers; an agent's, whose
process okena does not hold, only while its addresses answer.

| State | Meaning | Card offers |
|-------|---------|-------------|
| running | Its processes run (okena's) and every address answers | Stop (okena's), Remove (an agent's) |
| starting | Its services run; an address does not answer yet | Stop |
| not responding | An address has not answered for 30 s | Stop, or Remove for an agent's |
| unknown | An agent's environment not probed yet, or not answering for under 30 s (after a restart, until probed) | Remove |
| crashed (exit N) | A service exited with an error; its output is in the service's terminal | Restart, Remove |
| stopped | Stopped by a person or an agent, or its processes are gone | Restart (okena's), Remove |
| detecting | Waiting on okena's detection session; it starts when that is done | Cancel |
| deploying | A preview was asked for, or is of an earlier commit | |
| failed | Could not start; the card says why | Restart, Remove |

The daemon probes every address of a running environment each time the panel
or the floating summary asks (every 3 s while either is shown): the link's
`health` target, else a TCP connect to its port (`127.0.0.1` for a loopback
address). It remembers since when each address has not answered. Restart
starts it again with its backend; Remove stops it and takes it off the panel
(`test_env_stop` with `remove: true`).

When the daemon starts, the environments okena started are marked stopped
("okena restarted…"): their processes went with the old daemon. An agent's
stays, as unknown until probed.

The services are ordinary [services](services.md) of the checkout's project:
they show in its sidebar's Services list with their terminals and detected
ports. An `okena.yaml` reload leaves them alone. A daemon restart drops them,
and the record then shows as stopped.

## For agents (MCP)

| Tool | What it does |
|------|--------------|
| `okena_test_env_start` | `{backend?, target?: machine\|preview, checkout?}`. Starts one and returns its record (links, state). With no config it opens the detection session and returns a `waiting_for_agent` record |
| `okena_test_env_report` | `{url, role?, label?, tags?, description?, checkout?}`. Records a server the agent started itself, one row per call; `role` is `web` (default), `api`, `preview` or the agent's own word |
| `okena_test_env_status` | `{refresh?}`. Every environment with its services and each link's `health_status` (`up`/`down`), and what each checkout offers: its `modes` (`{name, label, summary}`), `preview_summary`, `requirements` checked (`{label, modes, state: met\|missing\|unknown, hint}`), `config` (`{source, path, yaml}`) and an open detection |
| `okena_test_env_stop` | `{target?, checkout?, remove?}`. `remove` also takes it off the panel |
| `okena_test_env_propose` | For the detection session: `{config?, done?, verified?, notes?}`. Checks and keeps a `test_env:`; `done` finishes and starts what waits |

The daemon actions behind them are `test_env_start`, `test_env_report`,
`test_env_status`, `test_env_stop` and `test_env_propose`, with `project_id`
set to the session; the panel also sends `test_env_detect`
(`{checkout_id?, start, backend?}`) and `test_env_save`. Records are kept on
the session (`AgentSessionState::test_envs`); the detection session is marked
with `AgentPurpose::TestEnvDetect { repo }`.

## Example

[`examples/test-env-okena.yaml`](examples/test-env-okena.yaml) is the config
for `acme/webapp`, a fictional web app, and the example the detection brief
shows. A test parses it, validates it and plans every mode. okena finds such a
config without anything committed to the repository: it is kept in the
profile's `test-envs/github-com-acme-webapp.yaml` (write it there, or let a
detection session propose it), and **Save to okena.yaml** copies it into the
main checkout, where `.git/info/exclude` already hides `okena.yaml`.

| Mode | Runs |
|------|------|
| `dev` (default) | A Node forwarder to `https://dev.example.com` and Vite pointed at it through `APP_PORT_BACKEND` |
| `staging` | The same against `https://staging.example.com`, with Vite in `--mode staging` (loads `frontend/.env.staging`) |
| `local` | `uv run app.py` (`APP_ENV=dev`, against a local Postgres) and Vite against it |
| preview | Labels the PR `preview`; `preview-frontend.yml` deploys `https://pr-<N>.preview.example.com` and posts the sticky comment okena reads |

| Component | Modes | Health | Why |
|-----------|-------|--------|-----|
| `frontend` (Web) | all | `/` | The Vite dev server. It listens on every interface (`host: true`, `allowedHosts: true`), so a devbox's tailnet name reaches it, and sends every backend call through its proxy to `localhost:$APP_PORT_BACKEND` |
| `api-proxy` | dev, staging | `/health` (the shared backend's) | Vite's proxy can only target `http://localhost`. The forwarder sets the shared backend's `Host`, passes websockets (`/ws`) and drops cookie `Domain` attributes |
| `backend` (API) | local | `/health` | The FastAPI app. It gets `APP_PORT_BACKEND` and `APP_PORT_FRONTEND`, which it builds its OAuth callback, magic-link and webhook URLs from |

Not a component, on purpose: the worker (a dev backend runs its jobs
in-process when no worker URL is set).

Its `worktree_setup:` copies `server/.env`, `frontend/.env` and
`frontend/.env.staging` from the main checkout and links
`frontend/node_modules`. The main checkout must have those files. Its
`requires:` says so, and the panel checks it: Node.js, the frontend's
`node_modules` and `.env` for every mode, `frontend/.env.staging` for
staging, uv, `server/.env` and a reachable Postgres (`pg_isready`) for local,
`gh auth status` for a preview.

Signing in from a non-localhost origin (a tailnet host) may need that host
in the auth provider's allowed origins.
