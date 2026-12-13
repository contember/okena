//! How far a change has got: its `tasks.md` groups and ticks, its proposal's
//! title, and where the newest version of it lives.
//!
//! A change in the `/build` flow is written on a `spec/<id>` branch in a
//! worktree (`.claude/worktrees/spec-<id>`), pushed, and merged later; agents
//! read it from `origin/spec/<id>` until then. So a change is looked for in
//! that worktree, in the checkout, on the spec branch, and in the archive, in
//! that order.
//!
//! `tasks.md` follows the shape a repository's `openspec/config.yaml` may ask for, which
//! is OpenSpec's own numbered groups plus plain bullets under each heading:
//!
//! ```text
//! ## 1. Export endpoint
//! - Linear: ENG-123
//! - Touches: src/api/export/
//! - Proves: exports-a-board-pack
//! - Model: opus-5
//! - [x] 1.1 Add the route
//! - [ ] 1.2 Test per scenario
//! ```

use okena_core::process::{command, safe_output};
use okena_core::spec_work::{SpecChangeStatus, SpecGroup, SpecLink};
use std::path::{Path, PathBuf};

/// A `- [ ]` / `- [x]` task line: `Some(ticked)`.
fn task_tick(line: &str) -> Option<bool> {
    let l = line.trim_start();
    let rest = l
        .strip_prefix("- ")
        .or_else(|| l.strip_prefix("* "))?
        .trim_start();
    if rest.starts_with("[ ]") {
        Some(false)
    } else if rest.starts_with("[x]") || rest.starts_with("[X]") {
        Some(true)
    } else {
        None
    }
}

/// `## 3. Title` (or `## 3 Title`): the group number and title.
fn group_heading(line: &str) -> Option<(u32, String)> {
    let rest = line.strip_prefix("## ")?.trim();
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let number: u32 = digits.parse().ok()?;
    let title = rest[digits.len()..]
        .trim_start_matches('.')
        .trim()
        .to_string();
    Some((number, title))
}

/// A plain `- Name: value` bullet under a heading, bold or not.
fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let l = line.trim_start();
    let rest = l
        .strip_prefix("- ")
        .or_else(|| l.strip_prefix("* "))?
        .trim_start()
        .trim_start_matches("**");
    let (key, value) = rest.split_once(':')?;
    if !key.trim().trim_end_matches("**").eq_ignore_ascii_case(name) {
        return None;
    }
    let value = value.trim().trim_start_matches("**").trim();
    (!value.is_empty()).then_some(value)
}

/// The first `ABC-123` in `text`: a ticket key, not the `NAN-…` placeholder.
fn ticket_key(text: &str) -> Option<String> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .find(|tok| {
            let Some((team, num)) = tok.rsplit_once('-') else {
                return false;
            };
            !team.is_empty()
                && team.chars().all(|c| c.is_ascii_alphanumeric())
                && team.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                && !num.is_empty()
                && num.chars().all(|c| c.is_ascii_digit())
        })
        .map(str::to_string)
}

/// The groups of a `tasks.md`. Tasks above the first numbered heading form a
/// group `0`, so a checklist written without groups still shows progress.
pub fn parse_tasks(md: &str) -> Vec<SpecGroup> {
    let mut groups: Vec<SpecGroup> = Vec::new();
    let mut loose = SpecGroup {
        number: 0,
        title: "Tasks".into(),
        ..Default::default()
    };
    let mut in_fence = false;
    for line in md.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if let Some((number, title)) = group_heading(line) {
            groups.push(SpecGroup {
                number,
                title,
                ..Default::default()
            });
            continue;
        }
        let current = groups.last_mut().unwrap_or(&mut loose);
        if let Some(ticked) = task_tick(line) {
            current.total += 1;
            if ticked {
                current.done += 1;
            }
        } else if let Some(v) = field(line, "Linear") {
            current.ticket = ticket_key(v);
        } else if let Some(v) = field(line, "Touches") {
            current.touches = Some(v.to_string());
        } else if let Some(v) = field(line, "Proves") {
            current.proves = Some(v.to_string());
        } else if let Some(v) = field(line, "Model") {
            current.model = Some(v.to_string());
        } else if let Some(v) = field(line, "Cancelled") {
            current.cancelled = Some(v.to_string());
        }
    }
    if loose.total > 0 {
        groups.insert(0, loose);
    }
    groups
}

/// The proposal's first `# ` heading.
pub fn proposal_title(md: &str) -> Option<String> {
    md.lines()
        .find_map(|l| l.strip_prefix("# "))
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

/// A change's files, as found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundChange {
    /// Where: a directory, or `origin/spec/<id>`.
    pub source: String,
    pub archived: bool,
    pub tasks: Option<String>,
    pub proposal: Option<String>,
}

/// Reads `<rev>:<path>` from the repository at `root`.
pub type GitShow<'a> = &'a dyn Fn(&Path, &str) -> Option<String>;

/// `git show <rev>` in `root`, when `root` is a checkout.
pub fn git_show(root: &Path, rev: &str) -> Option<String> {
    if !crate::git::is_repository_at_root(root) {
        return None;
    }
    let output = safe_output(command("git").arg("-C").arg(root).args(["show", rev])).ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn read_dir_change(dir: &Path, archived: bool) -> Option<FoundChange> {
    if !dir.is_dir() {
        return None;
    }
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).ok();
    Some(FoundChange {
        source: dir.to_string_lossy().into_owned(),
        archived,
        tasks: read("tasks.md"),
        proposal: read("proposal.md"),
    })
}

/// The archived folder of `change`: OpenSpec names it `YYYY-MM-DD-<id>`.
fn archived_dir(root: &Path, change: &str) -> Option<PathBuf> {
    let archive = root.join("openspec/changes/archive");
    let mut hits: Vec<PathBuf> = std::fs::read_dir(&archive)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name == change || name.ends_with(&format!("-{change}"))
        })
        .map(|e| e.path())
        .collect();
    hits.sort();
    hits.pop()
}

/// Find `change` in `roots` (each an OpenSpec root or a checkout of one):
/// the `/build` spec worktree first, then the checkout's own active change,
/// then the pushed spec branch, then the archive.
pub fn find_change(roots: &[PathBuf], change: &str, git: GitShow<'_>) -> Option<FoundChange> {
    if !okena_core::specs::is_kebab_id(change) {
        return None;
    }
    let rel = format!("openspec/changes/{change}");
    for root in roots {
        let worktree = root.join(format!(".claude/worktrees/spec-{change}")).join(&rel);
        if let Some(found) = read_dir_change(&worktree, false) {
            return Some(found);
        }
    }
    for root in roots {
        if let Some(found) = read_dir_change(&root.join(&rel), false) {
            return Some(found);
        }
    }
    for root in roots {
        let branch = format!("origin/spec/{change}");
        let tasks = git(root, &format!("{branch}:{rel}/tasks.md"));
        let proposal = git(root, &format!("{branch}:{rel}/proposal.md"));
        if tasks.is_some() || proposal.is_some() {
            return Some(FoundChange {
                source: branch,
                archived: false,
                tasks,
                proposal,
            });
        }
    }
    for root in roots {
        if let Some(dir) = archived_dir(root, change)
            && let Some(found) = read_dir_change(&dir, true)
        {
            return Some(found);
        }
    }
    None
}

/// The status of `link`'s change, looked for in `roots`. A link with no
/// change yet, or a change not found, answers with the link alone.
pub fn change_status(link: SpecLink, roots: &[PathBuf], git: GitShow<'_>) -> SpecChangeStatus {
    let found = link
        .change
        .as_deref()
        .and_then(|change| find_change(roots, change, git));
    let mut status = SpecChangeStatus {
        link: Some(link),
        ..Default::default()
    };
    if let Some(found) = found {
        status.groups = found.tasks.as_deref().map(parse_tasks).unwrap_or_default();
        status.title = found.proposal.as_deref().and_then(proposal_title);
        status.archived = found.archived;
        status.source = Some(found.source);
    }
    status
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::write;

    const TASKS: &str = "\
# Tasks

## 1. Export endpoint
- Linear: ENG-123
- Touches: src/api/export/
- Proves: exports-a-board-pack
- Model: opus-5
- [x] 1.1 Add the route
- [X] 1.2 Wire the service
- [ ] 1.3 Test per scenario

## 2 Export button
- **Linear:** [ENG-124](https://linear.app/acme/issue/ENG-124)
- [ ] 2.1 Button

```md
- [ ] not a task, in a fence
```

## 3. Old idea
- Linear: NAN-…
- Cancelled: replaced by group 2
";

    #[test]
    fn groups_carry_their_ticket_fields_and_ticks() {
        let groups = parse_tasks(TASKS);
        assert_eq!(groups.len(), 3);
        let g1 = &groups[0];
        assert_eq!((g1.number, g1.title.as_str()), (1, "Export endpoint"));
        assert_eq!(g1.ticket.as_deref(), Some("ENG-123"));
        assert_eq!(g1.touches.as_deref(), Some("src/api/export/"));
        assert_eq!(g1.proves.as_deref(), Some("exports-a-board-pack"));
        assert_eq!(g1.model.as_deref(), Some("opus-5"));
        assert_eq!((g1.done, g1.total), (2, 3));
        let g2 = &groups[1];
        assert_eq!((g2.number, g2.title.as_str()), (2, "Export button"));
        assert_eq!(g2.ticket.as_deref(), Some("ENG-124"));
        assert_eq!((g2.done, g2.total), (0, 1), "fenced lines are not tasks");
        let g3 = &groups[2];
        assert_eq!(g3.ticket, None, "the placeholder is no ticket");
        assert_eq!(g3.cancelled.as_deref(), Some("replaced by group 2"));
    }

    #[test]
    fn a_checklist_without_groups_is_one_group() {
        let groups = parse_tasks("- [x] a\n- [ ] b\n");
        assert_eq!(groups.len(), 1);
        assert_eq!((groups[0].number, groups[0].done, groups[0].total), (0, 1, 2));
        assert!(parse_tasks("no tasks here").is_empty());
    }

    #[test]
    fn the_proposal_title_is_its_first_heading() {
        assert_eq!(
            proposal_title("intro\n# Add board export\n## Why\n").as_deref(),
            Some("Add board export")
        );
        assert_eq!(proposal_title("## Why\n"), None);
    }

    fn no_git(_: &Path, _: &str) -> Option<String> {
        None
    }

    #[test]
    fn the_spec_worktree_wins_over_the_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        write(&root.join("openspec/changes/add-x/tasks.md"), "- [ ] old\n");
        write(
            &root.join(".claude/worktrees/spec-add-x/openspec/changes/add-x/tasks.md"),
            "- [x] new\n",
        );
        let found = find_change(std::slice::from_ref(&root), "add-x", &no_git).expect("found");
        assert!(found.source.contains("spec-add-x"));
        assert_eq!(found.tasks.as_deref(), Some("- [x] new\n"));
    }

    #[test]
    fn a_change_only_on_the_spec_branch_is_read_from_git() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let git = |_: &Path, rev: &str| -> Option<String> {
            (rev == "origin/spec/add-x:openspec/changes/add-x/proposal.md")
                .then(|| "# Add X\n".to_string())
        };
        let status = change_status(SpecLink::to_change("add-x"), &[root], &git);
        assert_eq!(status.source.as_deref(), Some("origin/spec/add-x"));
        assert_eq!(status.title.as_deref(), Some("Add X"));
        assert!(status.groups.is_empty());
    }

    #[test]
    fn an_archived_change_is_found_by_its_dated_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        write(
            &root.join("openspec/changes/archive/2026-12-01-add-x/tasks.md"),
            "## 1. A\n- [x] 1.1 a\n",
        );
        let status = change_status(SpecLink::to_change("add-x"), &[root], &no_git);
        assert!(status.archived);
        assert_eq!(status.progress(), (1, 1));
    }

    #[test]
    fn a_link_without_a_change_or_a_missing_change_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let roots = [dir.path().to_path_buf()];
        assert!(!change_status(SpecLink::default(), &roots, &no_git).found());
        assert!(!change_status(SpecLink::to_change("nope"), &roots, &no_git).found());
        // Not an id: never turned into a path.
        assert!(find_change(&roots, "../etc", &no_git).is_none());
    }
}
