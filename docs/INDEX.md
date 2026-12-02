# Okena docs — index

The map of everything under `docs/`. Read [`CLAUDE.md`](CLAUDE.md) for the rules.
When sources disagree, precedence is: the `CLAUDE.md` hierarchy (root + per-crate, binding) → active
sprint → decisions → reference → archive.

## Folders

- [`reference/`](reference/README.md) — how the system works now.
  Start with [`reference/spaces.md`](reference/spaces.md) if you are wondering
  why the sidebar shows one set of projects and not another.
- [`ideas/`](ideas/README.md) — proposals, no commitment.
- [`decisions/`](decisions/README.md) — ADRs (the *why*), immutable.
- [`backlog/`](backlog/README.md) — decided work, not yet scheduled.
- [`sprints/`](sprints/README.md) — active thematic work-plans.
- [`archive/`](archive/README.md) — shipped sprints + reference-worthy records.

## Also binding, outside docs/

Architecture and build rules live next to the code, not here:

- [`../CLAUDE.md`](../CLAUDE.md) — repo hub: build commands, crate map, module pointers.
- `crates/*/CLAUDE.md` — per-crate detail (`okena-workspace`, `okena-terminal`, `okena-git`).
- `crates/okena-app/src/**/CLAUDE.md` — desktop app, app coordinator, keybindings.
- `crates/okena-remote-server/src/CLAUDE.md`, `crates/okena-cli/src/CLAUDE.md`.
- [`../web/CLAUDE.md`](../web/CLAUDE.md), [`../mobile/rn/CLAUDE.md`](../mobile/rn/CLAUDE.md) — the two non-Rust clients.

## Active sprints

<!-- list the sprint files currently in sprints/ ; empty between sprints -->
- [Knowledge stores in the harness](sprints/sprint-2026-09-10-knowledge-stores.md) (2026-09-10)
- [Native terminal view (iOS + Android)](sprints/sprint-2026-10-17-native-terminal-view.md) — replace the JS/Skia renderer with Swift/Kotlin views over a Rust C ABI

## What's hot

<!-- hand-maintained, keep short: the few things actually in motion + what's next.
     If everything is "hot", nothing is. -->
- **Knowledge stores** — git-backed org knowledge repos, listed in the harness
  [Library](reference/library.md) beside OpenSpec roots and plain markdown
  folders ([sprint](sprints/sprint-2026-09-10-knowledge-stores.md),
  [ADR-0003](decisions/0003-knowledge-stores.md)). Launch briefs come from a
  store's templates ([reference](reference/knowledge.md#launch-prompts)), and
  every launcher can hand an agent map entries, specs, knowledge and skills
  ([launch context](reference/knowledge.md#launch-context)).
- **Project maps** — each repository maps its areas, concepts, and what it
  exposes and consumes, as docs plus a validated `project-map.yaml` written by
  an agent ([ADR-0010](decisions/0010-project-maps.md),
  [reference](reference/project-map.md)), scanned from and shown in a
  repository's project info panel, and linked to each other on both sides
  ([ADR-0011](decisions/0011-project-links-on-both-sides.md)), and seen
  together on the projects overview's [canvas](reference/project-map.md#the-canvas).
- **Extensions from git** — WASM components installed from a team's git repo,
  run sandboxed in the daemon, drawn natively in every client, and able to
  launch agent sessions ([ADR-0012](decisions/0012-wasm-extensions.md),
  [reference](reference/extensions.md), examples in `examples/extension-library`).
