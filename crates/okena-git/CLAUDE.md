# okena-git — Git Integration

Git status, diff parsing, and worktree operations for project directories.

## Files

| File | Purpose |
|------|---------|
| `lib.rs` | `GitStatus` — cached git status. Tracks branch, dirty state, ahead/behind counts. PR/CI types (`PrInfo`, `PrState`, `CiCheck`, `CiStatus`, `CiCheckSummary`). `validate_git_ref`. Re-exports the `repository` API. |
| `diff.rs` | Diff parsing — `DiffLine`, `DiffHunk`, `DiffResult`, `DiffMode` (unified/side-by-side). Parses `git diff` output into structured data. |
| `repository/` | Repository operations, split into submodules. `mod.rs` declares them, re-exports the public API (so `okena_git::repository::*` paths are unchanged), and holds shared private helpers (`require_success`, `path_str`, `head_branch_short`, `get_worktree_branches`, `network_command`) plus `#[cfg(test)] test_support` (shared `init_temp_repo` / `git_in`). |
| `repository/worktree.rs` | Worktree ops — `create_worktree`, `create_worktree_with_start_point` (both refuse a branch checked out elsewhere: `GitError::BranchCheckedOut`, `branch_in_use` checks it up front), `linked_worktree_checkout` (the linked worktree a path lies in, with its common dir, branch and main checkout), `remove_worktree`, `remove_worktree_fast`, `list_git_worktrees` (main + linked), `list_linked_git_worktrees` (linked only), stale-dir cleanup. Destructive ops take a freshly verified token: `VerifiedWorktree` (`verify_linked_worktree_fresh`) for tracked checkouts, `OrphanedWorktree` (`verify_orphaned_worktree` → `remove_orphaned_worktree`) for one whose metadata entry was pruned. |
| `repository/clone.rs` | Clone ops — `clone_repository` (runs on `Lane::Long`; a clone is network-bound and unbounded), `clone_dir_name` (the directory `git clone` would create, for prefilling), `validate_clone_url`. |
| `repository/upstream.rs` | A checkout against its upstream — `current_upstream` (checked-out branch + `UpstreamState`, one `for-each-ref`), `fast_forward_to_upstream` (`merge --ff-only @{upstream}`), `push_to_upstream` (`push <remote> HEAD:<upstream ref>`), `origin_url`. |
| `repository/init.rs` | Starting a repository — `is_repository_at_root` (a `.git` at exactly the path; probe with this before trusting upward discovery), `has_commit_identity` (`git var`), `init_repository`, `commit_paths` (commits only the given literal pathspecs, unstages them again on failure). |
| `store.rs` | Store checkout git shared by OpenSpec and knowledge stores (ADR-0009) — `status` (a `StoreGitStatus` with changed files from `status --porcelain -z`), `fetch`, `pull` (fast-forward of a clean checkout only), `commit` (only paths the status lists as changed), `push`. Errors are `StoreGitError` with stable codes. |
| `repository/branch.rs` | Branch ops — list/classify (`BranchList`), checkout/create/delete/push, `get_default_branch`, rebase, merge, stash, per-file stage/unstage/discard. |
| `repository/status.rs` | Working-tree status & diff stats — `StatusFetch`, `get_status`, `uncommitted_changes`/`DirtyCheck` + the `has_uncommitted_changes` view, `get_current_branch`, `get_head_sha`, `get_repo_poll_snapshot` (HEAD + `IndexStamp`, the poller's cheap change signal), diff-stats, ahead/behind & unpushed counts. |
| `repository/diff_memo.rs` | Private memo behind `worktree_diff` / `untracked_line_count`: per-file `(added, removed)` remembered across status walks of the same path, keyed by HEAD blob id + worktree stat, with a racy-mtime guard. |
| `repository/range_memo.rs` | Private memo behind ahead/behind and unpushed counts: `git rev-list --count hidden..tip`, keyed by common git dir + both commit ids, so a walk runs only when a tip moves. Shallow repositories and repositories with replace refs are walked every time (their ancestry can change under the same ids). Bounded by an idle TTL and an LRU cap. |
| `repository/ci.rs` | CI/PR integration — `fetch_pr_info`, `fetch_ci_checks` (the GraphQL queries behind `gh pr list --head` / `gh pr checks`, and REST `check-runs` + `status` for branches without a PR) plus the pure, unit-tested mapping (`pr_info_from_node`, `aggregate_checks`, `summarize_checks`, `branch_ci_summary`). Both return `PrFetch`/`CiFetch` so callers can tell "no PR / no checks" from a rate-limit refusal; `fetch_ci_checks` skips the request entirely while the upstream commit still matches a settled cached result. `fetch_open_pull_requests` lists every open PR of a repository (all pages, drafts included) with each one's checks and readiness, returning `RepoPrsFetch`; anything short of the whole list is `Failed`, so the poller keeps the list it has. |
| `repository/pull_requests.rs` | `list_pull_requests` — open PRs offered as worktree sources, over GraphQL: a `search` scoped to `repo:O/R is:pr is:open` narrowed by the user's text, plus a direct `pullRequest(number:)` lookup when the text is a PR number (search doesn't match numbers reliably). A failed number lookup means "no such PR", not an error. |
| `repository/gh.rs` | Finding the `gh` binary without trusting the inherited `PATH` (the Dock's lacks Homebrew): Settings' `gh_path` (file or directory, installed process-wide by the daemon via `set_gh_path`), then `PATH`, then the usual install directories. Every gh spawn goes through `gh_command()`; never `command("gh")`. |
| `repository/github.rs` | GitHub API plumbing for the poll path — the known GitHub hosts (github.com, `*.ghe.com` tenants, gh's `hosts.yml` logins, `GH_HOST`, and Settings' enterprise hosts installed process-wide by the daemon via `set_enterprise_hosts`) that gate `has_github_remote` and base-repo resolution, base-repo resolution (`remote.<name>.gh-resolved`, then `origin` > `upstream` > `github` — not gh's order, so a fork's PRs, opened in `origin`, are the ones found) and `github_repo_key` (its lowercased `owner/name` on github.com, `host/owner/name` elsewhere, the key repository PR lists are shared under), gh's per-kind endpoints (`api.<host>` for github.com and GHE.com, `<host>/api/v3` for GHE Server), the process-wide token cache (the env vars gh reads for that kind of host, else one `gh auth token --hostname` spawn per 30 min), rate-limit detection, and `GithubClient` (REST with `Link` pagination + GraphQL) over `okena_transport::http`. |
| `repository/paths.rs` | Path utilities — `get_repo_root`, `normalize_path`, `resolve_git_root_and_subdir`, `project_path_in_worktree`, `compute_target_paths`. |
| `branch_names.rs` | Branch name utilities and validation. |

## Key Patterns

- **Cached status**: Git status is cached in-memory and populated by background polling. `get_git_status` is non-blocking (returns cached data or None).
- **Remote git is non-interactive**: anything touching a remote (clone, fetch, push) is built with `network_command()`, never `command("git")`. Git prompts on `/dev/tty`, so a background child would take SIGTTIN and hang forever instead of failing.
- **The status poll may write the index**: gix status never writes the index
  back, so an unchanged file it had to read in full (touched, or racy) goes
  through its `clean` filter (e.g. `git-lfs clean`) on every poll.
  `gix_helpers::refresh_filtered_index` has `git update-index -q --refresh`
  record the new stat, in the background on `Lane::Long`, at most once a
  minute per repo, and only when an index path is routed to a `clean` filter.
  It runs without a timeout: the bus SIGKILLs on timeout, and a killed git
  leaves `.git/index.lock` behind. Not gix's `Outcome::write_changes`: it
  writes back the index read before the walk and could undo a concurrent
  `git add`; `update-index` re-reads it under `index.lock`.
- **Worktree content is read as git sees it**: read a worktree file through
  `repository::read_worktree_blob(root, rela)`, never `std::fs::read`. A symlink
  yields its target path (the blob git stores), a path under a symlinked
  directory is `NotFound`, `..`/absolute paths and other non-regular files are
  refused: a link to `/dev/zero` never reaches EOF, and opening a FIFO blocks.
  The open-type-length guard is `okena_core::regular_file::read`, shared with
  the file viewer's read actions in `okena-app-core`.
- **Worktree workflow**: Worktrees are managed as lightweight branch checkouts alongside the main repo.
- **Diff views**: UI for diffs lives in `crates/okena-views-git/src/diff_viewer/`.
- **The diff viewer loads per file**: `get_diff_files` lists the comparison
  without hunks, `get_file_diff` returns one listed file (both paths, so a rename
  stays paired; `:(top,literal)` pathspecs). The two must agree — the listing is
  the full diff minus hunks, and a test pins every per-file diff to its slice of it.
- **One path base for diffs and per-file mutations**: `FileDiff.old_path`/`new_path`
  and the `file_path` arguments of `get_file_*`, `stage_file`, `unstage_file` and
  `discard_file_changes` are **relative to the git worktree root**; `repo_path`
  may be any directory inside the repository (a monorepo subdir project included).
  The `git diff` invocations pin this with `--no-relative` — `diff.relative` in a
  user's config would otherwise move the base under a subdir project, and the
  mutations would then hit a same-named file at the root. Mutations run with
  `-C <worktree root> --literal-pathspecs`, so a filename containing `*` or `?`
  matches only itself. `get_blame` and `get_file_history` predate this contract
  and take their own bases — don't feed them diff paths without checking.
- **Dirty state has three answers, not two**: `uncommitted_changes` returns
  `DirtyCheck::{Known(bool), NotRepo, Unknown}`. gix answers in-process and the
  git CLI is the fallback for shapes it cannot walk (a sparse index, an
  unreadable directory); `NotRepo` is decided by a `.git` lookup up the tree, so
  a repository we merely failed to open cannot pass itself off as an absent one.
  `has_uncommitted_changes` folds `Unknown` into `true` for callers that only
  gate. **Any caller that escalates on `true`** — deriving a `--force`, say —
  **must match on `uncommitted_changes` and refuse on `Unknown`**, or an
  unreadable status becomes a forced destructive removal.
