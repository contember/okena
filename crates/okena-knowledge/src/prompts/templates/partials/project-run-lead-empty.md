---
description: What the lead of a project run is told when the project has no tickets yet: break it down into tickets the run then builds
---
None yet. The project has no tickets, so your first job is to make them; okena reads the project every minute and starts each ticket you file.

The project's write-up:

{description}

1. Read the write-up and the code in the repository, and ask me only what they cannot answer.
2. Split the work into tickets that are each one agent and one pull request, and file each in this project with `okena_create_task`, `container` set to `{project}`. Say in a ticket which others it waits on, so okena builds them in order.
3. When the work wants a person to test it at the end, file a last ticket titled `Verify: …` with the test steps: okena runs QA on it once every other ticket is done.
4. Tell me what you filed, in a short list.

Work that needs a decision before it can be split (a choice the write-up leaves open, an investigation whose outcome decides the rest) is a ticket of its own, filed first, that the others wait on.
