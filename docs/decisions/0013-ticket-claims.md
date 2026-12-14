---
id: 0013
title: Claim a ticket in the tracker before any machine works on it
status: accepted
date: 2026-12-14
---

# 0013 — Claim a ticket in the tracker before any machine works on it

## Context

okena runs on several machines for one person: a laptop and a devbox, say.
The desktop on the laptop connects to the devbox as a remote, but the devbox
does not see the laptop. The devbox's Linear label intake starts work on
labelled tickets every minute; if the same ticket was started on the laptop
(the Tasks pane, a project run, a coordinator's `okena_start_work`), the
intake did not know and started a second agent. Project runs and the intake
avoided each other only within one daemon.

The only state every machine reads is the ticket itself. The intake already
wrote `<prefix>:running` after starting, and every okena's intake skips a
ticket carrying it.

## Decision

Every start of work, on any daemon, claims the ticket before anything is
created: the `<prefix>:running` label and a comment naming the machine, the
session, the branch and a random token. Every start checks the ticket first
and refuses a claimed one; a person may override ("Start anyway"),
automations never do. Two claims written in the same moment are settled by
reading the comments again: the earliest comment written since the start
read the ticket wins, and the other backs off before starting. One rule ends
a claim, from the session and its PR (`okena_automations::claims::end`); a
machine only ends the claims it made.

The claim step runs in the daemon (`okena-daemon-core/src/claims.rs`) for
every `TaskStartWork`, off the command loop, so every client and every
automation gets it without doing anything.

## Consequences

- Older okena daemons respect a claim with no change: their intake already
  skips `okena:running`.
- A start costs a few more tracker requests (read, label, comment, read
  again), and a start on a provider or team that cannot carry the label goes
  unclaimed. Such a start is still checked against sessions on the same
  daemon.
- A stale claim (a machine gone for good) blocks automations until a person
  removes the label or starts anyway.
- Claims that are not an automation's are followed by a ledger on the
  daemon that made them, which must survive restarts
  (`<profile>/ticket_claims.json`).

## Alternatives considered

- **Machines tell each other.** Needs every machine to reach every other one;
  the devbox cannot reach the laptop, and a closed laptop answers nothing.
- **The label alone.** Two machines reading at once both see a free ticket;
  the label is a set, so neither can tell it lost. The comment's time and
  token give an order.
- **Claim after starting** (as the intake did). Leaves a window in which a
  second machine starts too, and a lost race would have to stop an agent
  already running.
