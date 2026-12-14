# decisions (ADR)

One file per significant architectural/product decision: `NNNN-<slug>.md`
(monotonic, never reused). Copy [`_template.md`](_template.md).

**Immutable.** Once a decision is Accepted, don't rewrite it — to change course,
write a *new* ADR and set the old one's status to `Superseded by NNNN`.

Write one when the choice (a) constrains future work, (b) rejected a real
alternative, or (c) someone will later ask "why did we do it this way?". Otherwise
a commit message suffices.

## Log

<!-- newest last; one line each: NNNN — title — status (date) -->

0009–0012 were written on this fork as 0004–0007 and took the next free
numbers when upstream's ADRs 0004–0007 were merged in (older notes may still
cite them by the old numbers). New ADRs continue after the highest number
on either side.

- 0001 — [Split Okena into a headless daemon and thin clients](0001-headless-two-process-daemon.md) — accepted (2026-06-29)
- 0002 — [A window is a filtered viewport, not a partition](0002-window-as-viewport.md) — accepted, cross-window-ops bullet superseded by 0008 (2026-05-12)
- 0003 — [Knowledge stores are kind-folder git repos with an okena-owned registry](0003-knowledge-stores.md) — accepted; commit and push superseded by 0009 (2026-09-10)
- 0004 — [Run the AI account proxy as its own process](0004-ai-proxy-process.md) — accepted (2026-10-07)
- 0005 — [Keep AI routing policies in the proxy, keyed by a project segment in the URL](0005-ai-routing-policies-in-the-proxy.md) — accepted (2026-10-08)
- 0006 — [Connect claude panes to remote clients through a Bun preload, hooks and an MCP channel](0006-claude-remote-via-bun-preload.md) — accepted (2026-10-16)
- 0007 — [Serve AI proxy management on a private socket, not the inference port](0007-ai-proxy-management-on-a-private-socket.md) — accepted (2026-10-21)
- 0008 — [Let a project be moved to another window](0008-move-project-between-windows.md) — accepted (2026-10-29)
- 0009 — [okena commits and pushes store checkouts through one shared store-git module](0009-store-commit-and-push.md) — accepted (2026-09-12)
- 0010 — [A project map is agent-written docs plus one validated manifest in the repo's knowledge root](0010-project-maps.md) — accepted (2026-09-13)
- 0011 — [Links between projects are written into both projects' maps](0011-project-links-on-both-sides.md) — accepted (2026-09-13)
- 0012 — [Extensions from git run as sandboxed WASM in the daemon and return declarative views](0012-wasm-extensions.md) — accepted (2026-09-18)
- 0013 — [Claim a ticket in the tracker before any machine works on it](0013-ticket-claims.md) — accepted (2026-12-14)
