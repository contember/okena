# Codex session recovery in Okena

The Codex `SessionStart` hook reports the main conversation's ID to Okena.
Okena uses that exact ID when restoring a pane. Use an Okena build that includes
`okena agent report codex` and make sure a matching `okena` or `okena-cli` executable is
on the pane's `PATH`. The command syntax was checked against Codex CLI 0.175.0.

## Set up the hook

1. Find your Codex hook file. If `CODEX_HOME` is set, use
   `$CODEX_HOME/hooks.json`. Otherwise use `~/.codex/hooks.json` on macOS and
   Linux or `%USERPROFILE%\.codex\hooks.json` on Windows.
2. If the file is absent, copy [hooks.json](hooks.json) there. If it already
   exists, append the example's matcher group to your existing
   `hooks.SessionStart` array, creating the array if needed. Keep the existing
   entries and other events.
3. In an Okena pane, run `codex --no-daemon`. Without `--no-daemon`, panes
   share one Codex server whose hooks carry the first pane's environment, so a
   conversation started in one pane is saved on another. Open `/hooks` in Codex and
   approve the **Okena session recovery** hook. The embedded Codex server
   keeps the pane's environment available to the hook. [Codex hook setup and
   trust](https://learn.chatgpt.com/docs/hooks), [Codex daemon environment in
   v0.175.0](https://github.com/openai/codex/blob/rust-v0.175.0/codex-rs/app-server-daemon/README.md).

The hook is labelled **Okena session recovery** in `/hooks` through its
`statusMessage` field. Codex CLI 0.175.0 uses that field as the handler's title;
without it the handler appears as `Unnamed hook`. Keep the definition and its
executable path stable: trust is saved against the hook's hash, and changing
the definition requires another review. The hook must be installed persistently
for future automatically resumed processes to capture later `/new` sessions;
a one-run `-c` override is not a persistent installation.

The example uses a guarded helper command, with `commandWindows` for
PowerShell. It tries `okena-cli`, then the release binary `okena`, checking
`--help` for the `agent` command before reporting. This avoids an older desktop
binary's command-line fallback. It skips panes without `OKENA_TERMINAL_ID` and
stays silent when neither compatible helper is available.

## Start or resume a conversation

```text
codex --no-daemon
codex resume --no-daemon SESSION_ID
```

Replace `SESSION_ID` with the conversation's UUID when resuming manually.
After `/new`, send the first prompt so Codex can deliver `SessionStart` with
the new UUID. Once that event reaches Okena, the pane's saved session points to
the new conversation. Recovery uses the reported ID, even when several
conversations share a working directory. [Codex v0.175.0 session
initialization](https://github.com/openai/codex/blob/rust-v0.175.0/codex-rs/core/src/session/session.rs),
[Codex v0.175.0 turn hooks](https://github.com/openai/codex/blob/rust-v0.175.0/codex-rs/core/src/session/turn.rs).

Okena's automatic recovery requires `auto_resume_agent_sessions` to be on and
the saved pane to be restored without a live backend process. See
[Session resume](../../docs/reference/agent-status.md#session-resume).

For a manual recovery check, use a temporary Okena profile and separate psmux
sessions. Keep the existing `CODEX_HOME` to use the ordinary login, or explicitly
prepare a separate authenticated home if account isolation is needed.
In that setup, resume a test conversation, run `/new`, submit a
prompt, then restore the Okena workspace and check that the new conversation
reopens.
