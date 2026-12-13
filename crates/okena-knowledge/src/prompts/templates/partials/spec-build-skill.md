---
description: The repository has its own /build skill; run it rather than okena's version of the flow
---
This repository has its own `/build` skill (`.claude/skills/build/SKILL.md`){idea_note}. Run `/build` with the idea and sources above as its argument and follow the skill: it decides the interview, the change on its `spec/<id>` branch, the Linear project, the tickets and the dispatch. Run OpenSpec only the way the skill says (`{cli}`).

The skill dispatches tickets with okena's intake labels (`okena:build`, `okena:build-n-merge`). Before you dispatch, run `okena automations intake --dry-run`: if the intake on this machine is off or has no trigger for the label you are about to add, add it anyway and tell me which trigger to set up.
