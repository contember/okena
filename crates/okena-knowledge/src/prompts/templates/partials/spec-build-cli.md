---
description: The repository has no /build skill; follow OpenSpec directly and file tickets through okena
---
This repository has no `/build` skill of its own, so follow OpenSpec directly with `{cli}`:

1. Read the code, the existing `openspec/specs/` and the sources, then ask me only what they cannot answer: at most two rounds.
2. Run `{cli} new change <id>` (kebab-case, verb first), then write each artifact in the order `{cli} status --change <id> --json` gives, from `{cli} instructions <artifact> --change <id> --json`. Put the sources as links in the proposal's `## Source` section and my answers in a `## Decisions` section.
3. Split `tasks.md` into independent `## N.` groups — one ticket, one agent, one pull request each — and run `{cli} validate <id> --strict`.
4. Show me the change. When I say go, file one task per group with okena's task tools (`okena_create_task`), add each key under its group as `- Linear: <key>`, and start an agent per group with `okena_start_work`, telling it which group of which change it builds.
