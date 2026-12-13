> **OUTCOME — shipped 2026-12-13 in v0.10.0.** OpenCode wherever Claude and Codex are:
> launch with brief and model (`OPENCODE_CONFIG_CONTENT`, `@okena-env:`
> launch args), okena's MCP and a status plugin layered through
> `OPENCODE_CONFIG`, on-screen permission detection, resume by `ses_` id.
> Shipped in v0.10.0 (one squashed change on main). Verification: `cargo test --workspace` 6032
> passed; one ~$0.002 smoke run against a real model. Deferred: usage bars and
> the AI proxy (not applicable), a model list in the launcher, status for
> OpenCode started by hand in a pane.

# Sprint — OpenCode as a first-class agent (2026-12-13)

**Goal.** Everything okena does for Claude and Codex works for OpenCode
(`opencode`), as far as OpenCode allows.

**Theme.** Every agent integration was Claude-, Codex- or Copilot-specific:
the launcher lists, the per-agent options, MCP injection, status hooks, session
identity and resume. OpenCode joins each of those tables, and the two places
where OpenCode differs (no config flag, non-UUID session ids) get the small
general mechanism they need.

## OpenCode facts confirmed (v2.5.1, `/opt/homebrew/bin/opencode`)

How each was confirmed is in brackets.

- TUI flags: `opencode [--standalone] [--server url] [--auto] [-c|--continue]
  [-s|--session id] [-p|--prompt text] [directory]`. **No `--model`, no
  `--agent`, no config flag on the TUI.** The positional argument is a
  *directory*, not a prompt. [`opencode --help`; the root command's param
  table in the binary's bundled JS]
- `--session <id>`: "Session ID to continue, or to create if it does not
  exist". A launch named with an okena-generated `ses_…` id created exactly
  that session. [one pty run, see Run log]
- `--prompt` is submitted on start in the full TUI. [same run: the session got
  the prompt as its first user message]
- Session ids: `"ses_" + 12 hex (descending time) + 14 base62`; the only check
  is "starts with `ses`". [binary: `t.check(kh("ses"))`, `uF(!0)`; DB
  `~/.local/share/opencode/opencode.db` table `session_v2`]
- The TUI talks to a shared **background service** by default; that service
  ignores the client's environment. `--standalone` starts a private
  `opencode serve --stdio` child that inherits the pane's environment (so
  `OKENA_TERMINAL_ID` reaches okena's MCP server and the plugin).
  [`opencode debug config` with and without `--standalone`;
  `--print-logs` shows the spawned `serve --stdio`]
- Config layering, lowest first: `~/.config/opencode/opencode.json(c)` →
  `$OPENCODE_CONFIG` (a file) → `$OPENCODE_CONFIG_CONTENT` (inline JSON). The
  user's own config stays. `$OPENCODE_CONFIG_DIR` *replaces* the global dir,
  so it is not used. [`opencode debug config --standalone` with each set]
- v2 config keys: `model: "provider/model"`, `mcp.servers.<name> = {type:
  "local", command: [...], environment, disabled}`, `plugins: [...]` (local
  entries are directories or `file://` URLs; a single file is skipped),
  `permissions: [{action, resource, effect}]`. [schema
  `https://opencode.ai/config.json`; opencode.ai/docs/config, /mcp-servers,
  /plugins, /permissions]
- v2 plugin: a module whose default export is `{ id, setup(ctx) }`;
  `ctx.event.subscribe()` is an async iterable of `{type, data}`. [the
  `@opencode/plugin@2.5.1` npm types; the loader's error "Plugin must export a
  default definition with an id and an effect or setup function"; a probe
  plugin loaded through `OPENCODE_CONFIG_CONTENT`]
- Events seen/declared: `session.created {sessionID, parentID?}`,
  `session.execution.started|succeeded|failed|interrupted {sessionID}`,
  `session.usage.updated {sessionID, cost, tokens}`, `permission.asked {id,
  sessionID, action, resources}`, `permission.replied {sessionID, requestID,
  reply}`, `form.created {form:{sessionID}}`, `form.replied|cancelled`.
  [probe plugin log; schemas in the binary]
- TUI permission prompt text: "Permission required", options "Allow once",
  "Always allow", "Reject". [strings in the binary's TUI chunk]

## Refs re-verified at HEAD (2026-12-13)

- ✔ Harness registry, resume argv and `session_from_hook` per agent id —
  `crates/okena-agent-harnesses/src/lib.rs:36-150`.
- ⚠ Persisted session ids must be UUIDs (`is_uuid_like`) —
  `crates/okena-core/src/agent_session.rs:145,174`. OpenCode's are not.
- ✔ Per-agent tables: options `agent_options.rs:40`, MCP/hook injection
  `agent_mcp.rs:38,169,204`, resume `agent_resume.rs:33,51`, prompt
  `specs.rs:695`, models `okena-core/src/agent_model.rs:118-136`.
- ✔ Known agents: `okena-core/src/agents.rs:19`, launcher looks
  `okena-app/src/views/agent_session/launch.rs:24`, pane strip icons
  `okena-views-terminal/src/layout/new_terminal_menu.rs:41`.
- ✔ Launch args are argv only; env reaches a pane through the launch plan —
  `okena-terminal/src/backend.rs:79`, `pty_manager.rs:1383,2923`; the brief
  reference is resolved at spawn in `okena-terminal/src/brief_file.rs:87`.
- ✔ Hook transport `okena agent-event <signal>` and `okena agent report
  <agent>` — `okena-cli/src/agent_event.rs`, `okena-cli/src/agent.rs`.

## Work units

### WU1 — Session ids that are not UUIDs (S)

- **Scope.** `is_valid_session_id`: a UUID, or an OpenCode `ses_` id
  (`ses_` + 1–64 ASCII alphanumerics). Used wherever a session id is
  captured, persisted or resumed.
- **Witness.** `agent_session` tests accept `ses_…`, reject shell
  metacharacters, `ses_` alone, and over-long ids.

### WU2 — Environment for a launch, in argv (S)

- **Problem.** OpenCode takes config only from the environment; a launch is
  a stored argv.
- **Scope.** `@okena-env:NAME=VALUE` arguments: stored in the launch like the
  brief reference, taken out of argv at spawn and set on the process.
- **Witness.** `okena-terminal` tests: the token leaves argv, the variable is
  in the launch environment, a brief reference still resolves beside it.

### WU3 — Harness: identity and resume (S)

- **Scope.** `OpenCodeHarness` (`id "opencode"`): `opencode --session <id>`;
  `session_from_hook` accepts a root `SessionStart` with a `ses_` id.
  Task-session resume (`agent_resume.rs`): okena names the session at launch
  (`--session <generated ses_ id>`), restart resumes it.
- **Witness.** Harness and `agent_resume` unit tests.

### WU4 — Launch: prompt, model, options, MCP, status plugin (M)

- **Scope.** `--prompt <brief>`; `--standalone`; `--auto` option; model via
  `OPENCODE_CONFIG_CONTENT={"model":…}` (template, pick, or the new default
  model setting); okena's MCP server and a generated status plugin via
  `OPENCODE_CONFIG=<profile>/agent-opencode.json`.
- **Witness.** Unit tests of the argv, the generated config and the plugin
  source; a probe run of the generated plugin.

### WU5 — Status (M)

- **Scope.** The plugin maps events to `okena agent-event` signals
  (execution started → `turn-started`, permission/form asked →
  `needs-input`, replied → `tool`, execution ended → `turn-ended`), reports
  root sessions with `okena agent report opencode`, and the cost with a new
  `agent-event usage` signal. Screen fallback: the daemon treats OpenCode's
  permission prompt on screen as needs-input.
- **Witness.** `agent_event` tests for `usage`; screen-detection tests.

### WU6 — Everywhere an agent is chosen (S)

- **Scope.** `AGENT_COMMANDS`, launcher looks + icon, pane strip, harness
  settings page (agent chip, OpenCode section: auto-approve, default model,
  extra args), settings setters, setup files, web New agent dialog and
  `resumable`, MCP tool description.
- **Witness.** Existing list-consistency tests extended.

### WU7 — Docs (S)

- `docs/reference/agent-status.md`, `configuration.md`, and lists of agents.

## Out of scope (explicit)

- Usage bars and the AI proxy: OpenCode bills through whichever provider it
  is configured with; there is no OpenCode account limit to show. Not
  supported.
- Skills/subagents loaded into the session (Claude's `--plugin-dir`):
  OpenCode gets their paths in the brief, like Codex and Copilot.
- The OSC 9001 `lbl=` route for OpenCode (a hand-run `opencode` outside an
  okena launch): the plugin is only handed to launches okena makes.

## Decisions

- `--standalone` on every OpenCode launch: without it the shared background
  service reads neither okena's config nor the pane's `OKENA_TERMINAL_ID`.
  Cost: one private server per pane.
- Two variables, not one: the model goes in `OPENCODE_CONFIG_CONTENT` with
  the options (it is part of what a restart keeps), okena's MCP server and
  plugin in `OPENCODE_CONFIG` with the injection (off when injection is off).
- The env token is general (`@okena-env:`), not OpenCode-specific: it is the
  argv-shaped way to give any launch a variable, and the name is validated.
- The `agent_mcp_args` override does not apply to OpenCode: it has no MCP
  flag to override.

## Sequencing

WU1 → WU3; WU2 → WU4 → WU5; WU6 and WU7 last.

## Run log

- One paid smoke run (about $0.002, `google-vertex/gemini-3.1-flash-lite`,
  prompt "Reply with just the word ok") confirmed `--session <new id>`,
  `--prompt` submission, the model from `OPENCODE_CONFIG_CONTENT` and the
  event stream above.
- The generated plugin and config were loaded by `opencode serve` (2.5.1)
  through `OPENCODE_CONFIG` with a stand-in `okena` that logs its calls: a
  new session ran `okena agent report opencode` with the `ses_` id and the
  pane's `OKENA_TERMINAL_ID`, and the MCP server was started as `okena mcp`.
  No prompt was sent. `opencode plugin list` / `mcp list` against a server
  report "none" even then; they do not read the server's config.
- OpenCode's MCP client sends a `server/discover` probe before `initialize`;
  `okena mcp` answers it with method-not-found and OpenCode falls back to
  `initialize`.
