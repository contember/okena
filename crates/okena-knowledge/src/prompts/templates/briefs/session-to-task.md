---
name: session-to-task
description: Brief an agent to file one Linear ticket for work a session already did, its PRs attached, and link the session
for: session-to-task
model: sonnet
---
The agent session "{session}" did work that has no ticket. File one Linear ticket for it so it is tracked.

What the session did:
{work}

- Draft the title and description from the work: what changed and why, in a few sentences a teammate can follow. Show me the draft before you file it.
- File it with `okena_create_task`, then attach each pull request above to it (a link in the description when you cannot attach). Merged work goes to Done with `okena_set_task_state`; work in an open pull request goes to In Review.
- Link the session to it: call `okena_report_spec` with `"session": "{session_id}"`, `"ticket": "<the new key>"`, and `linear_project` when you filed it in one.
- Ask me whether it should also get a Linear project and an OpenSpec change. If I say yes, tell me to use "Create spec from this session" on the session.

{>reporting}
