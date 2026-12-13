---
name: spec-build
description: Brief an agent to take an idea through the repository's own OpenSpec process — interview, change, tickets, dispatch
for: spec-build
model: opus
---
Take this idea through the OpenSpec process of the repository at `{root_path}`:

{title}{kind}{description}{sources}

{workflow}

Keep okena told where the change stands with `okena_report_spec`, sending only what changed:
- as soon as the change id is picked: `{ "change": "<id>", "phase": "shaping" }`;
- once the Linear project and tickets exist: `linear_project` and `verify_ticket`, then `"phase": "building"` when agents are dispatched;
- `"phase": "testing"` when every ticket is done and the Verify ticket waits for me, and `"phase": "done"` once the change is archived.

okena shows this on every session working on the change and flags the change when it needs me. When an interview question needs me, ask it and report `okena_report_status` with `needs_input` and the question. When the change is ready for me to test, report `ready_for_review` with the Verify steps.{context}

{>context-lookup}

{>reporting}
