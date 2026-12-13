---
name: session-to-spec
description: Brief an agent to write the OpenSpec change for work a session already did, file its Linear project and tickets, and link the session
for: session-to-spec
model: opus
---
The agent session "{session}" did work that has no spec yet. Write the OpenSpec change for it after the fact, in the repository at `{root_path}`, so it is tracked like any other change.

What the session did:
{work}

{workflow}

This change is written after the work, so adapt the process:
- Read the branches, commits and pull requests above before you ask me anything; interview me only about what they leave open.
- The proposal says what was built and why. `tasks.md` has a group for the work already done and a group for each piece that is left.
- Create the Linear project and a ticket per group. File the work that is already merged as tickets in Done with its pull requests attached, and the work in open pull requests as tickets In Review.
- Dispatch only the groups that are left, and only once I agree.

Link the session to the change as soon as you have its id: call `okena_report_spec` with `"session": "{session_id}"` and the `change`, then again with `linear_project` once the project exists. Report your own progress with `okena_report_spec` without `session`, as for any spec.

{>reporting}
