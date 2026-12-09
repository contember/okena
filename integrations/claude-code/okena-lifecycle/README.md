# okena-lifecycle — Claude Code plugin

Reports Claude Code's lifecycle to [Okena](https://github.com/contember/okena) so
the pane's tab, the sidebar **Agents** section, and desktop notifications reflect
what the agent is doing. It does this by emitting Okena's agent-status escape
sequence (`OSC 9001`) to the terminal on lifecycle events — no network, no
config files written, works only inside an Okena pane (a silent no-op elsewhere).

Session identity is also reported through `okena agent report claude-code` on
`SessionStart`, including resume and `/clear`. Put a matching `okena` or `okena-cli` executable on the pane's `PATH`.
The guarded native hook checks `--help` for the `agent` command before reporting
and stays silent outside Okena or when neither compatible helper is available. This transport works on Windows without `/dev/tty`.
Only the root conversation updates the saved identity; subagent tool events
and a late `SessionEnd` cannot replace it. The OSC fallback captures identity
on Unix; ordinary lifecycle indicators still use OSC on all existing hooks.

`okena agent show <terminal>` inspects the remembered identity without launching
an agent. Turn on `auto_resume_agent_sessions` to resume it automatically when
the backend process is gone; a surviving psmux/tmux session is simply attached.

The recovery handler has the spinner label **Okena session recovery**.
Claude Code's `/hooks` browser identifies it by the `okena-lifecycle` plugin
and shows its command. Once the plugin is installed and enabled for the
workspace, its hooks run on subsequent starts and resumes without Codex's
per-handler hash review. Workspace trust and organization policy still apply.
`SessionStart` reports the conversation on startup, resume, and `/clear`;
Okena restores the latest reported ID with `claude --resume SESSION_ID` in the
saved working directory. Install the plugin persistently so it also loads in
the resumed process. See the [Claude hook reference](https://code.claude.com/docs/en/hooks)
and [plugin trust documentation](https://code.claude.com/docs/en/plugins/security).

## Install

From a clone of the okena repo (the `integrations/claude-code` dir is the
marketplace):

```
/plugin marketplace add ./integrations/claude-code
/plugin install okena-lifecycle@okena
```

Or enable it non-interactively in `~/.claude/settings.json`:

```json
{
  "enabledPlugins": { "okena-lifecycle@okena": true }
}
```

## What it maps

| Claude Code hook | Reported state |
|------------------|----------------|
| `UserPromptSubmit` | `working` |
| `PreToolUse` | `working` (about to run a tool) |
| `PostToolUse` | `working` (tool finished — work resumes) |
| `Notification` | `blocked` (needs permission / input: `permission_prompt`, `elicitation_dialog`, `elicitation_url_dialog` only — `idle_prompt` and other notifications leave the status as is) |
| `Stop` | `done` |
| `StopFailure` | `error` (an API error ended the turn; the status text says why) |
| `SessionStart` | `clear` (reset stale status) |
| `SessionEnd` | `clear` (agent exited) |

`PreToolUse` / `PostToolUse` are the recovery edges: when you answer a blocked
agent (permission grant, or a question mid-turn) Claude Code does **not** fire
`UserPromptSubmit`, so without them the pane stays stuck on `blocked` while the
agent is actually busy again.

See [`docs/reference/agent-status.md`](../../../docs/reference/agent-status.md) for the full model,
the `OSC 9001` wire format, and debugging (the `OKENA_AGENT_STATUS_LOG` env var).
The bundled `scripts/okena-agent-status.sh` is agent-agnostic — anything that can
run a command can call it directly.
