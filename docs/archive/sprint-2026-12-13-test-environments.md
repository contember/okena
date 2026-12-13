> **OUTCOME — shipped 2026-12-13 in v0.10.0.** Per-session dev servers and preview
> deployments from the session panel, its Start dialog and MCP: `test_env:` in
> okena.yaml (modes, shared backends, `requires:`), okena's own detection
> session with validated proposals and a per-repo profile store, live health
> and derived liveness (a card is running only while its process runs and
> answers), ports from 47000–49999, and a gold-example config. Shipped in v0.10.0 (one
> squashed change on main). Verification: `cargo test --workspace` 6032 passed, gpui gate
> empty for okena-daemon and okena-cli. Deferred: no built-in forwarder (a config's
> shared-backend modes need Node), detection beyond JavaScript for the
> heuristic fallback, Save to okena.yaml drops YAML comments, web and mobile
> clients do not draw the section.

<!--
On close, prepend an OUTCOME block here, then `git mv` this file to ../archive/:

> **OUTCOME — shipped YYYY-MM-DD.** <one-paragraph result.> Commit map: WU1 → <sha>,
> WU2 → <sha>, … Verification: <the gate command + numbers>. Backlog closed:
> <ids deleted/rescoped>. Deferred: <honest notes>.
-->

# Sprint — Test environments (2026-12-13)

**Goal.** A person can try what an agent changed with one click: a dev server
(or a preview deployment) of the agent's checkout, started from the session
panel or by the agent itself, with its link in the panel.

**Theme.** cmd-twr's "Start Dev" button is something people miss in Okena.
These items are one feature, seen from four sides: config and detection,
running it in the daemon, the panel, and the MCP tools. It is done when the target
repository runs in each of its modes from the panel: frontend against dev, frontend
against staging, frontend + local backend, and preview. Another repository has
to work as well, through `test_env:`, detection, or the agent.

## Refs re-verified at HEAD (2026-12-13, `ad786001`)

- ✔ `okena.yaml` holds `services`, `docker_compose`, `worktree_setup`. Parsed by `OkenaProjectConfig` (`crates/okena-services/src/config.rs:7`) and loaded per project (`load_project_config`).
- ✔ Okena services run as PTYs, with crash state, restarts and port detection (`crates/okena-services/src/manager/commands.rs:211`). They are keyed `(project_id, name)`, and a reload drops any service not in `okena.yaml` (`manager/lifecycle.rs:425-440`).
- ✔ Worktrees already get ports from a per-machine range, default 41000-49999 (`okena-core/src/worktree_setup.rs:63`). `assign_ports` keeps a name's port and drops names it is not given (`okena-workspace/src/worktree_setup.rs:338`). The ports reach terminals, services and hooks as checkout env (`CheckoutEnvSync`).
- ✔ Session state crosses the wire unchanged in `AgentSessionState` (`okena-core/src/harness.rs:309`). It is `Default`, and only 4 literals build it, all with `..Default::default()`.
- ✔ `ApiProject` has 23 struct literals and no `Default`. A new field there would touch every one of them and collide with the parallel OpenSpec sprint, so this sprint keeps state off it.
- ✔ A session's checkouts are `agent_links::is_related` (`okena-state/src/agent_links.rs:24`), the same rule the panel's WORKTREES list uses.
- ✔ Daemon-only actions get an exhaustiveness arm in `execute/mod.rs` and an id-translation arm in `okena-app/src/action_dispatch.rs`. The remote client prefixes ids `remote:<conn>:` (`okena-transport/src/client/id.rs:1`).
- ✔ `RemoteProjectSnapshot::host` is the remote host, "used for port badge URLs" (`okena-workspace/src/remote_sync.rs:18`).
- ✔ The MCP server's tools are `okena-cli/src/mcp.rs`. A write goes through `current_session()` + `action()`.
- ✔ How the target repository runs: a Python backend; a Vite frontend that in dev mode proxies `/api` and the rest to a backend on localhost, so the backend URL cannot be pointed elsewhere; shared dev and staging backends; frontend previews deployed for a PR labelled `preview`, announced in a sticky PR comment, with no `workflow_dispatch`.
- ✔ The tool Okena replaces ran dev servers as per-project services, one session per branch, ports from a fixed range with sibling ports exported to each other.

## Work units

### WU1 — `test_env:` schema, planning and detection (M)

- **Problem.** Nothing in okena.yaml says how to run a checkout for testing, or in which modes.
- **Verify first.** okena.yaml is parsed by serde with default fields, so a new optional key is backward compatible.
- **Scope.** `okena_core::test_env`:
  - the spec: components with frontend/backend/proxy roles, shared backends, `vars`, preview;
  - `{{var}}` templating, backend resolution, `plan`, `problems`;
  - JS detection, the agentic prompt;
  - preview helpers: dispatch/label args, reading the URL from comments and deployments;
  - the record kept on the session.
  `OkenaProjectConfig::test_env`.
- **Acceptance / witness.** `cargo test -p okena-core test_env` (22) and `-p okena-services the_example_sample_plans_every_mode`. The example sample parses, has no problems, and plans `dev`/`staging`/`local` with the right env.
- **Touch points.** `crates/okena-core/src/test_env.rs`, `crates/okena-services/src/config.rs`, `docs/reference/examples/test-env-okena.yaml`.

### WU2 — Test-env services in the service manager (S)

- **Problem.** Services come only from okena.yaml, and a reload drops anything else.
- **Scope.** `start_test_env_services` / `remove_test_env_services` / `test_env_service_names`. Services are prefixed `test-env: `, and a reload skips them.
- **Acceptance / witness.** `a_test_env_survives_an_okena_yaml_reload_and_replaces_its_own_set`, `a_test_env_needs_the_project_loaded_and_its_prefix`.
- **Touch points.** `crates/okena-services/src/manager/{test_env,lifecycle,mod}.rs`.

### WU3 — Daemon start / stop / report / status (L)

- **Problem.** Nothing starts an environment for a session's checkout.
- **Scope.**
  - `TestEnv{Start,Stop,Report,Status}` actions, appended at the end of the `ActionRequest` enum.
  - Checkout resolution: the tasks' worktrees, else the session dir.
  - Ports through `assign_worktree_ports` (`test-env:<component>`, exported as `OKENA_TEST_ENV_PORT_*`).
  - Agentic mode through `AgentSendInstruction`.
  - Preview through `gh` on the blocking pool, behind a `Gh` trait.
  - Records on `AgentSessionState::test_envs`.
  - Settings `test_env.host` / `bind_host`.
- **Acceptance / witness.** Nine `okena-daemon-core` tests, including:
  - staging start of the example config: proxy and frontend, distinct ports in range, `APP_PORT_BACKEND` = the proxy port, the link on `test_env.host`, ports reused on restart;
  - agentic ask then report;
  - preview of the example config with a fake `gh`: it labels the PR and reads the sticky comment;
  - workflow dispatch plus deployment URL.
  The gpui gate stays empty.
- **Touch points.** `crates/okena-daemon-core/src/{test_env,command_loop}.rs`, `crates/okena-core/src/api.rs`, `crates/okena-workspace/src/settings.rs`.

### WU4 — Session panel section (M)

- **Scope.** TEST ENVIRONMENT in `agent_session/test_env.rs`:
  - environment cards: state from the record plus the checkout's services, links, Stop;
  - per checkout: backend chips, Start (or "Ask the agent"), Preview, Refresh;
  - a loopback link of a remote project is rewritten to the connection's host.
  One call added in `render.rs`, one field in `mod.rs`.
- **Acceptance / witness.** `agent_session::test_env` tests: id prefixing, URL rewrite, state from services. `cargo build`.
- **Touch points.** `crates/okena-app/src/views/agent_session/{test_env,mod,render}.rs`, `crates/okena-transport/src/remote_action.rs`.

### WU5 — MCP tools (S)

- **Scope.** `okena_test_env_start` / `_report` / `_status` / `_stop`. The task-verify brief tells agents to hand over a URL.
- **Acceptance / witness.** `mcp::test_env_tests`: each body decodes as the daemon's action, and a bad call is refused before anything is sent.
- **Touch points.** `crates/okena-cli/src/mcp.rs`, `crates/okena-knowledge/src/prompts/templates/briefs/task-verify.md`.

### WU6 — Docs (S)

- **Scope.** `docs/reference/test-environments.md`, a pointer in `services.md`, the indexes, and the CLAUDE.md file tables.

### WU7 — v2: detection session, health, rows (L)

After the first build was tried: "Ask the agent to start it" only injected a
message into the person's chat, and a running server showed as a truncated
`htt…` link.

- **Scope.**
  - Schema: component `label`, `description`, `health`; backend `description`; `Link` gains `role`, `tags`, `description`, `health` (all additive, `serde(default)`).
  - `okena_core::test_env::{validate, choose, repo_key, StoredTestEnv, links_of}`.
  - Detection session: `Flow::TestEnvDetect` + `briefs/test-env-detect.md`, `AgentPurpose::TestEnvDetect { repo }`, `execute::test_env_detect::open_detect_session` (app-core), and in the daemon `TestEnvDetect` / `TestEnvPropose` / `TestEnvSave`, the per-repository store in `<profile>/test-envs/`, starts waiting on a detection, `probe` + `annotate_health` in `TestEnvStatus`.
  - MCP `okena_test_env_propose`; `okena_test_env_report` takes `role`, `tags`, `description`.
  - Panel: rows with dot, label, full `host:port`, copy, open, tags, hover description; detection row with Open session; Re-detect; Save to okena.yaml; 3 s poll.
  - The gold-example config, `docs/reference/examples/test-env-okena.yaml`.
- **Acceptance.** Unit tests: validation of every mode and every refusal, precedence (core and on disk), the store's round trip and key collisions, propose/done, an open detection, waiting starts, `okena.yaml` save keeping keys, health probes against a local listener, MCP bodies, the panel's pure helpers, the brief rendering with literal `{{port}}`.
- **Touch points.** `crates/okena-core/src/{test_env.rs,api.rs,harness.rs}`, `crates/okena-knowledge/src/prompts/{flows.rs,defaults.rs,mod.rs,templates/briefs/test-env-detect.md}`, `crates/okena-app-core/src/workspace/actions/execute/test_env_detect.rs`, `crates/okena-daemon-core/src/{test_env.rs,command_loop.rs}`, `crates/okena-cli/src/mcp.rs`, `crates/okena-app/src/views/agent_session/test_env.rs`, `docs/reference/examples/test-env-okena.yaml`.

## Out of scope (explicit)

- **Surviving a daemon restart.** Test-env services are not in okena.yaml, so a restarted daemon does not reconnect them. The record then shows "stopped" and Start brings it back. Persisting them like `service_terminal_ids` is follow-up work.
- **A built-in forwarder.** The example's shared-backend modes run a `node -e` forwarder from the config. If several repos need one, an `okena`-native proxy component would remove the Node dependency.
- **Fetching staging secrets.** A staging env file must exist in the main checkout. It is not fetched. A `worktree_setup.secret_files` entry could fetch it.
- **Auth provider allowed origins** for tailnet hosts. That is admin work in each repository's own setup.
- **Backend previews.** A workflow that redeploys a shared dev environment replaces it for everyone, so okena never triggers one.
- **`tailscale serve` (HTTPS on ts.net)** for open-able ports. Plain `http://<devbox>:<port>` works over the tailnet ACL.
- **Detection beyond JS** in the guess (Python, Rust, compose-only apps). The detection session covers them.
- **Waiting starts across a daemon restart.** They are kept in memory; the record says "detecting" until Start or Cancel.
- **Closing the detection session when it is done.** It stays open so a person can read what it did.
- **A per-project override of `test_env:`** in workspace.json, like `worktree_setup` has. Repository config only, for now.
- **CLI subcommand** (`okena test-env …`). The MCP tools and the actions cover agents and scripts.
- **Web/mobile clients** do not draw the section yet. The data is in the snapshot (`agent.test_envs`).

## Decisions

- **Extend okena.yaml and services; no parallel format.** An environment runs as ordinary services of the checkout's project, so logs, crash state, port detection and the sidebar come for free. The `test-env: ` prefix keeps them apart from okena.yaml's services.
- **Ports come from the worktree port range,** kept on the checkout's row as `test-env:<component>`. Each is also exported as `OKENA_TEST_ENV_PORT_<COMPONENT>`, never as the component's `port_env`. Two components may both use `$PORT`, and a checkout-wide `PORT` would leak into every terminal.
- **Records live on `AgentSessionState`, not `ApiProject`.** They are per session and persisted, they cross unchanged, and they need no new wire field (see the refs). Live service state is read from the checkout's services, not copied.
- **Modes are backends.** `local` runs backends; a named shared backend runs frontends plus `proxy` components. That covers "frontend only against dev/staging" and "frontend + own backend" without a separate mode enum, and it works for a localhost-only Vite proxy.
- **Templating is `{{var}}`,** and an unknown name is an error. Shell `$VARS` stay usable, and typos surface.
- **Preview: request, then read.** okena never builds a preview itself. It dispatches a workflow or labels the PR, then reads the URL from the PR comment, the deployments, or the spec's template. Refresh never requests again. Stop never tears down.
- ~~**Agentic fallback** reserves a port first~~ (v1). Replaced in v2: see below.
- **v2: okena detects with a session of its own, never the person's agent.** One per repository (`AgentPurpose::TestEnvDetect { repo }`), reused while open; finished when it proposes with `done`. Its result is checked by the daemon (`validate` plans every mode), so the agent iterates against real errors rather than a person finding them at Start.
- **v2: precedence is okena.yaml > detected > guess.** The repository's own word always wins; the detected config is a stand-in a person can promote with Save to okena.yaml.
- **v2: the detected config is kept per repository in the daemon's profile** (`test-envs/<slug>.yaml`, keyed `github.com/owner/name` from `origin`, else the main checkout's path). Every worktree and clone shares it, a devbox keeps its own, and nothing is committed to the repository. YAML, so a person can read and edit it.
- **v2: health is probed by the daemon on status,** off the command loop, against `127.0.0.1:<port>`: the daemon is on the machine that runs the server, and the client may not reach it. Not stored: it is a reading, not state.
- **v2: a link carries `role`, `tags` and `description`;** where it runs is added by the client (it knows the connection), the backend by the daemon.
- **v2: one config is the brief's gold example,** read from `docs/reference/examples/test-env-okena.yaml`, so improving one improves the other.
- **Devbox links** use the daemon's `test_env.host` setting. Unset, the desktop rewrites loopback links of remote projects to the connection's host.

## Sequencing

WU1 → WU2 → WU3. Then WU4 and WU5 in parallel, then WU6.

## Run log

- The target frontend could not be pointed at a remote backend in dev mode. This led to the `proxy` role and `{{backend_port}}`.
- The target repository's previews have no `workflow_dispatch`: a PR label requests them, and deployments are created with `ref=main`. This led to `preview.label`, comment reading and the URL template; the deployments lookup stays for other repos.
- A `port_env` check for duplicates was wrong: components run in their own processes. It was dropped, and the port is exported under its own name instead.
- `#[test]` inside `okena-app` modules that glob-import `gpui::*` resolves to gpui's test macro (a recursion-limit error). Import the tested items by name.
- v2, re-reading the target repository: the backend builds OAuth and magic-link URLs from the frontend's port, which the old config did not set. A worker runs in-process on a dev backend without a worker URL, so it is not a component. Vite proxies a websocket, so the forwarder passes upgrades.
- v2: prompt templates treat `{{`/`}}` as literal braces, so the brief writes `{{{{port}}}}` to show `{{port}}`; a test checks it.
- v2: the preview worktree could not be merged from this agent's worktree: git outside the agent's own worktree is refused by isolation.
