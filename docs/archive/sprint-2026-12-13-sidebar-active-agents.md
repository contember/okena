> **OUTCOME — shipped 2026-12-13 in v0.10.0.** An Active agents view in the sidebar
> (needs you → working → recent, most recent first, idle > 24h hidden behind
> Show all, order held while hovered, `Cmd+K Cmd+V`) and agent cards drawn in
> three emphasis tiers from the same classification. Shipped in
> v0.10.0 (one squashed change on main). Verification: `cargo test --workspace`
> 6032 passed. Deferred: an all-spaces view, a setting for the idle cutoff,
> the web client's own list. Decided: "waiting" stays in Recent (dimmed).

# Sprint — sidebar Active agents view (2026-12-13)

**Goal.** A sidebar view that shows only the agents that need you, then the
busy ones, then the recently quiet ones — across every project — instead of
every agent under its project.

**Theme.** The Agents tab groups sessions under their repo, so the one agent
waiting on a permission prompt sits among a dozen idle ones. The batch: a flat,
attention-ordered alternative view, and card styling that makes the three
kinds (needs you / working / idle) readable without reading the state label.
Success: an agent asking for input is the first card in the list and the most
visible one on screen.

## Refs re-verified at HEAD (2026-12-13)

- ✔ What an agent is doing is resolved by the daemon (`okena_core::agent_activity::AgentActivity`,
  `wants_attention`); the sidebar reads it per session via `Workspace::agent_activity` and
  `card_state` — `crates/okena-core/src/agent_activity.rs:31`, `crates/okena-views-sidebar/src/agent_card.rs`.
- ✔ `Waiting` is deliberately *not* attention — `agent_card.rs` test `waiting_without_a_reason_is_not_attention`.
- ✔ `ProjectData::last_activity_at` is stamped by the daemon (`Workspace::bump_activity`) and mirrored
  for remote projects (`remote_apply.rs:307`).
- ✔ The Agents tab already has a project-grouped list (`render_agents_list`) and a per-window
  `AgentSortMode`; per-window view state lives in `WindowState` and is set via `notify_data`
  (`crates/okena-state/src/window_state.rs`, `crates/okena-workspace/src/state.rs` `set_agent_sort_mode`).
- ✔ The Projects activity view already freezes its order while the pointer is over the sidebar
  (`Sidebar::activity_pointer_inside`, `sidebar/render.rs`).
- ⚠ Agent cards' left bar was coloured by status in ad786001 but at one alpha for every state, and the
  state label was the only strong signal.
- ⚠ The web client's sidebar is a separate React implementation (`web/src/components/agents/AgentsList.tsx`):
  no shared logic to reuse.

## Work units

### WU1 — pure ordering + per-window view (S)

- **Scope.** `okena-state/src/active_agents.rs`: `AgentTier::of`, `arrange` (tier, recency, id; idle
  cutoff 24h with hidden count; show-all), `hold_order`. `WindowState::agent_list_view`
  (`AgentListView::{ByProject, Active}`), setter on `WorkspaceData` and `Workspace`.
- **Acceptance.** Unit tests in `active_agents.rs`, `window_state.rs`, `windows.rs`.

### WU2 — card emphasis tiers (S)

- **Scope.** `CardEmphasis::of(AgentTier)` (pure) applied to Agents-list cards, sub-agent lines and
  Projects-tree agent rows: needs you strong + bold, working clear, idle dimmed (hover restores).
- **Acceptance.** `agent_card.rs` tests on the tier table.

### WU3 — Active view (M)

- **Scope.** `sidebar/active_agents_view.rs`: gather rows, arrange, hold while hovered, section headers,
  footer with hidden count / Show all, relative time on cards, 30s redraw tick, view toggles in the
  list's options menu, Next Agent in Active order.
- **Acceptance.** `window_test.rs`: recency order, stale hidden then shown, click focuses, grouped view
  still the default.

### WU4 — action + docs (S)

- **Scope.** `ToggleActiveAgents` (`cmd-k cmd-v`), palette description; `docs/reference/agent-status.md`,
  `spaces.md`, `configuration.md`.

## Out of scope (explicit)

- **All spaces in the Active view** — a click on another space's agent has to switch space (a daemon
  round-trip) before it can focus; the space dot already marks a space with an agent waiting.
- **Web client** — separate React sidebar; port the view there as its own change.
- **Configurable idle cutoff** — a constant (`DEFAULT_IDLE_CUTOFF_MS`) until someone asks.
- **Keyboard cursor in the Agents tab** — neither Agents view has one today.

## Decisions

- The view is a layout of the existing Agents tab, not a third tab: same cards, same menu, same history
  button.
- Current space only (see above).
- `Waiting` is idle, matching `wants_attention` everywhere else.
- An idle agent with no activity stamp is kept (nothing says it is old).
- Hold scheme: while hovered, rows keep place and section; new rows append; gone rows drop.

## Sequencing

WU1 → WU2 → WU3 → WU4, one commit each.

## Run log

- Card emphasis was folded in mid-sprint at the user's request (WU2), sharing WU1's `AgentTier`.
