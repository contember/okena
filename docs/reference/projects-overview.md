# Projects overview

The **Projects** entry of the sidebar's nav (`ShowProjectsOverview`,
`Cmd+K Cmd+P` / `Ctrl+K Ctrl+P`): one card per repository, with what is going
on in it. No terminals; clicking through gets to them.

In okena every worktree and every agent session is a project of its own, and
a repository checked out on two machines (this one and a devbox, say) is two
projects. The overview folds them back into the repository they belong to, so
one real project is one card, whatever machines it is on.

Code: `crates/okena-app/src/views/projects_overview/` (the cards: `model.rs`
builds them, `render.rs` draws them) and
`crates/okena-app/src/views/window/project_cards.rs` (when the page shows).

## Which repositories get a card

Every top-level project — not a worktree, not an agent session — that the
window shows, in the order the sidebar lists them:

- only the active [space](spaces.md)'s;
- inside the window's folder filter, when one is set;
- not hidden in this window. A hidden repository has no card.

Repositories of the same name on different machines share a card, unless
their GitHub repositories are known and differ (read off the pull request
links their git status carries, `github_repo`). The checkout on this machine
leads the card: the card opens it and its header's git facts are its; without
one, the first listed leads.

**Hide projects without terminals** (`hide_projects_without_terminals`) does
not apply: a card is not a terminal.

## What a card shows

From the top, each part only when it has something to say:

- **Header:** name, path, and the leading checkout's own branch, its
  ahead/behind against upstream, its uncommitted line counts, its branch's PR
  and the CI state (a chip that opens the checks list). On a card that spans
  machines the path gives way to a row per machine: its name, the branch
  checked out there and the path. The card's outline is tinted while anything
  needs attention.
- **Needs attention:** see [below](#needs-attention).
- **Agents:** the agent sessions working in the repository or any of its
  worktrees, on any machine (`active_agents::pick_for_card`). Every live one
  is listed, however long it has been quiet — wanting you first, then
  working, then waiting at its prompt — followed by up to five recent ones:
  done or stopped, but active within the last 24 hours (the Active view's
  idle cutoff), most recent first. The rest — quiet for longer, never active,
  or past the five — sit behind a footer ("3 older agents", or "No recent
  agents · 3 older" when nothing else is listed) that unfolds them inline,
  most recent first, and folds them away again. The heading counts the
  listed ones. A row has the session's state (stopped when nothing runs in it), its
  task key and title when it is linked to one, the worktree it works in, the
  machine it runs on (on a card that spans machines), and the last status it
  reported. A session belongs to a repository as the Agents list groups it
  (`agent_links::session_repos`): the repository of the worktrees on its
  tasks, else the repositories it was given, else the checkout it runs in.
  Closed sessions are left out.
- **Open pull requests:** the repository's open PRs, from anyone
  (`ApiGitStatus.repo_pull_requests`, the list the project info panel shows):
  number, title, author, what stands in the way of merging (conflicts, review
  decision, unresolved threads) and CI. One list per card, whichever
  machine's poll brought it. Yours first, then those opened from a branch
  checked out in the repository or one of its worktrees on any machine, then
  the rest.
  The first six are listed, the rest counted. No list — not on github.com, no
  token, or no poll answered yet — no section.

"Yours" means opened by the account the local daemon's `gh` is logged in as.
The page asks the local daemon once (`pull_requests_mine`, the same call Home
makes) when it is first shown; until it answers, or when it cannot, nothing is
marked yours.

## Needs attention

The section a card leads with, and only when it has something:

- **Agents** waiting on you — a question, a permission prompt, work ready for
  review, a blocker; what Home calls *Needs you*
  (`AgentActivity::wants_attention`) — and agents that said they are done.
  The state is the daemon's, as everywhere else. A stopped agent is not
  listed, whatever it last said.
- **Pull requests** that are yours or come from one of the repository's
  checkouts and cannot merge as they are: failing checks, conflicts, or
  changes requested. Without a PR list, each checkout's own branch PR is
  checked instead. A pull request flagged by several machines is listed once.

A worktree whose checkout was deleted is not listed: the daemon removes its
row within 30 s (`worktree_stale_sweep`), and a worktree whose creation failed
is rolled back the same way.

## Getting to the terminals

- **The card** (anywhere outside its rows) opens the repository as focus mode
  does: its column and its worktrees' columns, with their terminals.
- **A machine row** opens that machine's checkout the same way.
- **An agent row**, or an agent under *Needs attention*, focuses that session
  on its own.
- **A pull request row** opens it on GitHub; its CI chip opens the checks.
  The repository's pull request list carries only the counts, so the chip
  reads the checks from the repository's daemon (`git_pr_checks`) when it
  opens, and again when the counts change, as the project info panel does.

The way back is the nav's Projects entry.

## Layout

Cards are laid out in as many columns as fit at about 380 px each, up to four,
and the page scrolls. The footer's layout button on this page offers **Cards**
and **Canvas**: the canvas ([project maps](project-map.md#the-canvas)) shows
the same repositories as map cards. The column arrangements (side by side,
stacked, grid) and the Info / Terminals switch are for project columns: they
apply to a focused project and the Agents overview, not here. The overview's
[status lanes](status-board.md) switch has no columns to arrange on this page.

The page has no search or filter bar: with one card per repository there are
few enough to read whole, and the quick switcher (`Cmd+P` / `Ctrl+P`) finds a
project by name.
