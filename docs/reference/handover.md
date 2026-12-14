# Handover: moving an agent to another machine

A running agent session can move to another machine that runs okena, for
example a devbox, and carry on there. The same agent keeps the same
conversation, branch and uncommitted changes. You can leave the laptop and
the work keeps going.

- **Desktop:** in an agent session's panel, **Move to `<connection>`** sits
  next to Close. There is one for each remote connection that is connected
  now.
- **CLI:** `okena project handover <session> --to <connection>`.
- **API:** `{"action":"agent_handover","project_id":…,"to":…}`. `to` is a
  remote connection's name or id from this machine's `remote_connections`.

## What moves

| | How |
|---|---|
| **Commits on the branch** | Pushed to a hidden ref `refs/okena/handover/<transfer>` on the repository's own `origin`. The ref is deleted as soon as the other machine has fetched it, whether or not the move succeeds. The branch itself is never pushed. |
| **Uncommitted and untracked changes** | Committed into a throwaway commit on top of HEAD, using a temporary index. Your checkout and index are not touched. On the other machine they are laid over the new worktree as uncommitted changes again (`git restore --source`). Ignored files (`.env`, `node_modules`) do not move: the worktree's creation hook makes its own. |
| **The conversation** | Claude's transcript `~/.claude/projects/<dir>/<id>.jsonl`, plus the sub-agent files under `<id>/`. It is uploaded in pieces over the remote API and placed under the receiving user's `~/.claude` (or `$CLAUDE_CONFIG_DIR`). Paths under the old checkout are rewritten to the new one. |
| **The session record** | Its name, task link, goal, purpose and reported status and assets. |

The other machine then:

1. finds its own clone of the repository by `origin` URL (`git@host:a/b` and `https://host/a/b` count as one);
2. points the branch at the commit. It reuses the branch name when the branch is new there, or only behind and not checked out. Otherwise it creates `<branch>-handover-<id>`, so the other machine's own work on that branch is never moved;
3. cuts a worktree of it, running the usual creation hooks (ports, env files);
4. starts the session with `claude --resume <id>` and a note saying what moved, which directory and branch it now has, and that dev servers and ports did not come along. It then continues the task, or keeps waiting if it was waiting on you.

A work session's tickets are [claimed](automations.md#ticket-claims) on the
other machine (label and a comment naming it), over this machine's claim;
this machine then deletes only its own claim comment and stops following
the ticket, so closing the session here does not free it.

When that succeeds, the session here is **closed**. Its worktree and branch stay, as Close always leaves them. If any step fails after the agent was stopped, the agent is resumed here and nothing changes.

## Requirements and limits

- The receiving okena must have this feature. The sender checks that before stopping anything.
- **Claude Code only**, and only sessions okena named a conversation for (`--session-id`, every session started since conversations were named). The agent has to have answered at least once, so its transcript exists.
- The session's directory must be inside a git checkout with an `origin` that both machines can push to and fetch from.
- One repository per session. A session that spans several worktrees is not supported yet.
- It goes one way: from the machine whose desktop you click on, to a remote connection. To bring a session back, the other machine would need a connection to this one.

## Code

- `okena-core/src/handover.rs`: the bundle, URL matching, Claude's directory naming and the agent's arrival note.
- `okena-daemon-core/src/handover.rs`: both ends' git and HTTP work, which runs on the blocking pool:
  - `agent_handover` (send)
  - `agent_handover_upload`
  - `agent_handover_receive`
- `okena-app-core/.../execute/handover.rs`: `agent_handover_attach`, the receiver's workspace step: the worktree, the changes, the conversation and the session.
- Desktop button: `views/agent_session` (`move_to`).
