//! The launch flows, and the variables each one fills.
//!
//! ADR-0003 reserved `for:` in a template's frontmatter for "the launch flows
//! the template applies to" and left which flows exist undefined. This is that
//! definition: the contract between okena, which fills the variables, and an
//! organisation, which writes the prose around them.
//!
//! It is deliberately a closed set. A template naming a flow okena does not
//! have is a typo the user wants to hear about, not an extension point —
//! nothing would ever render it.

use std::fmt;

/// The folder a root keeps its launch briefs in, relative to the root.
///
/// Named here because it is the one place that decides it: the built-ins are
/// materialized into it, resolution reads from it, and the Library
/// shows it as a directory of its own.
pub const BRIEFS_DIR: &str = "templates/briefs";

/// A point at which okena briefs an agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Flow {
    /// Starting work on a task, with worktrees.
    TaskStart,
    /// Starting one agent on several tasks at once, each in worktrees of its
    /// own. Apart from [`Flow::TaskStart`] because there is no one branch to
    /// name: the agent is told which worktrees belong to which task.
    TasksStart,
    /// How an agent working on a task plans its steps and proves each one
    /// through okena's verification tools. Never sent alone: it is rendered
    /// into [`Flow::TaskStart`]'s `verify`, and is a flow of its own so a team
    /// can rewrite how its agents verify without touching how they start.
    TaskVerify,
    /// Breaking a task into sub-tasks. Reads and writes through okena's MCP
    /// tools rather than doing the work.
    TaskBreakDown,
    /// Deciding how a task with sub-tasks splits among agents, and starting
    /// them. Distinct from breaking down: the children already exist, and what
    /// is being decided is how many agents the work is worth.
    TaskCoordinate,
    /// Deciding how a set of tasks the user picked by hand splits among
    /// agents, and starting them. Apart from [`Flow::TaskCoordinate`] because
    /// the tasks share no parent, and the coordinator has no worktree at all:
    /// it runs in the checkout it was started in and changes nothing there.
    TasksCoordinate,
    /// Drafting a new task from a title and a kind.
    TaskCreate,
    /// Rewriting a task that exists: asking what it would otherwise guess,
    /// then updating its title and description in place.
    TaskRefine,
    /// Drafting an OpenSpec change into a scaffolded directory.
    SpecDraft,
    /// Adding to or updating a knowledge root.
    KnowledgeDraft,
    /// Writing or updating the documents of a freeform origin, which has no
    /// layout to brief the agent on.
    FreeformDraft,
    /// Changing one open document — a spec, a change file, a knowledge entry
    /// or a freeform document — at the user's request, without committing.
    DocumentRefine,
    /// A free-form session against a goal the user typed.
    AgentSession,
    /// Building an okena extension from a summary the user typed, started
    /// from the Extensions page. Apart from [`Flow::AgentSession`] because
    /// the brief is the point: the docs, the template and the target an
    /// extension is built against are the same every time, and only the
    /// summary changes.
    ExtensionBuild,
    /// Writing or updating a repository's project map (ADR-0010).
    ProjectScan,
    /// Finding the links between several repositories and writing each into
    /// both of their maps (ADR-0011).
    ProjectsScan,
    /// Telling a looped agent its PR's CI failed.
    LoopCiFailed,
    /// Telling a looped agent its PR has review threads to address.
    LoopReview,
    /// Telling a looped agent its PR conflicts with its base.
    LoopConflict,
    /// Telling a looped agent its branch must catch up with its base.
    LoopBehind,
    /// Telling a looped agent that reported done that its goal does not hold yet.
    LoopNotDone,
    /// Nudging a looped agent idle with its goal unmet.
    LoopStalled,
    /// Finishing the setup of a machine okena joined over SSH.
    MachineSetup,
    /// This machine's orchestrator: the one session that sees and steers
    /// every other one.
    Orchestrator,
    /// Taking an idea through a repository's own OpenSpec process — its
    /// `/build` skill when it has one — from the New task form, with the
    /// sources attached. Apart from [`Flow::SpecDraft`], which fills in a
    /// change okena already scaffolded: here the process picks the change.
    SpecBuild,
    /// okena's own session that works out how a repository runs for testing
    /// and proposes its `test_env:` (`docs/reference/test-environments.md`).
    TestEnvDetect,
    /// Finding the spec work a session belongs to when its branches, tickets
    /// and files name none: a small model reads what the session did and
    /// answers with JSON. Run headless — it never writes into the session.
    SpecDetect,
    /// Turning a session's work into an OpenSpec change after the fact: what
    /// was built, what is left, the Linear project and tickets, the merged
    /// work filed as done.
    SessionToSpec,
    /// Turning a session's work into one Linear ticket, its PRs attached.
    SessionToTask,
    /// QA at the end of a project run: test the project's built work as a
    /// whole on its Verify ticket, and file a fix ticket for each failure.
    /// Rendered into `task-start`'s note, like [`Flow::TaskVerify`].
    ProjectVerify,
    /// The lead of a project run: an orchestrator scoped to one run, opened
    /// in the repository's main checkout, that watches the workers the run
    /// starts, answers and unblocks them and keeps the person told. Rendered
    /// into `agent-session`'s goal.
    ProjectRunLead,
    /// Drawing a wireframe of a UI change and getting it reviewed in okena
    /// before the UI is built (`docs/reference/wireframes.md`): sent to the
    /// session's own agent, or the brief of a wireframe agent started for it.
    WireframeCreate,
}

impl Flow {
    /// Stable id: the `for:` value, and the template's file name.
    ///
    /// Kebab-case because it is both, and because these are read and typed by
    /// people far more often than they are matched in code.
    pub const fn id(self) -> &'static str {
        match self {
            Flow::TaskStart => "task-start",
            Flow::TasksStart => "tasks-start",
            Flow::TaskVerify => "task-verify",
            Flow::TaskBreakDown => "break-down",
            Flow::TaskCoordinate => "task-coordinate",
            Flow::TasksCoordinate => "tasks-coordinate",
            Flow::TaskCreate => "task-create",
            Flow::TaskRefine => "task-refine",
            Flow::SpecDraft => "spec-draft",
            Flow::KnowledgeDraft => "knowledge-draft",
            Flow::FreeformDraft => "freeform-draft",
            Flow::DocumentRefine => "doc-refine",
            Flow::AgentSession => "agent-session",
            Flow::ExtensionBuild => "extension-build",
            Flow::ProjectScan => "project-scan",
            Flow::ProjectsScan => "projects-scan",
            Flow::LoopCiFailed => "loop-ci-failed",
            Flow::LoopReview => "loop-review",
            Flow::LoopConflict => "loop-conflict",
            Flow::LoopBehind => "loop-behind",
            Flow::LoopNotDone => "loop-not-done",
            Flow::LoopStalled => "loop-stalled",
            Flow::MachineSetup => "machine-setup",
            Flow::Orchestrator => "orchestrator",
            Flow::SpecBuild => "spec-build",
            Flow::TestEnvDetect => "test-env-detect",
            Flow::SpecDetect => "spec-detect",
            Flow::SessionToSpec => "session-to-spec",
            Flow::SessionToTask => "session-to-task",
            Flow::ProjectVerify => "project-verify",
            Flow::ProjectRunLead => "project-run-lead",
            Flow::WireframeCreate => "wireframe-create",
        }
    }

    /// What to call it in the UI.
    pub const fn label(self) -> &'static str {
        match self {
            Flow::TaskStart => "Start work on a task",
            Flow::TasksStart => "Start work on several tasks",
            Flow::TaskVerify => "Plan and verify a task",
            Flow::TaskBreakDown => "Break a task down",
            Flow::TaskCoordinate => "Split a task among agents",
            Flow::TasksCoordinate => "Split picked tasks among agents",
            Flow::TaskCreate => "Draft a new task",
            Flow::TaskRefine => "Refine a task",
            Flow::SpecDraft => "Draft a spec change",
            Flow::KnowledgeDraft => "Write knowledge",
            Flow::FreeformDraft => "Write documents",
            Flow::DocumentRefine => "Change a document",
            Flow::AgentSession => "Free-form session",
            Flow::ExtensionBuild => "Build an extension",
            Flow::ProjectScan => "Map a project",
            Flow::ProjectsScan => "Link projects",
            Flow::LoopCiFailed => "Loop: CI failed",
            Flow::LoopReview => "Loop: review comments",
            Flow::LoopConflict => "Loop: conflicts",
            Flow::LoopBehind => "Loop: behind base",
            Flow::LoopNotDone => "Loop: not done yet",
            Flow::LoopStalled => "Loop: stalled",
            Flow::MachineSetup => "Set up a machine",
            Flow::Orchestrator => "Orchestrator",
            Flow::SpecBuild => "Start a spec (OpenSpec)",
            Flow::TestEnvDetect => "Detect a test environment",
            Flow::SpecDetect => "Find a session's spec work",
            Flow::SessionToSpec => "Turn a session into a spec",
            Flow::SessionToTask => "Turn a session into a task",
            Flow::ProjectVerify => "Project run: QA",
            Flow::ProjectRunLead => "Project run: lead",
            Flow::WireframeCreate => "Draw a wireframe",
        }
    }

    /// Where a store keeps this flow's brief, relative to the root.
    ///
    /// A flat file per flow under `templates/briefs/`, so the mapping from
    /// "which brief is this" to "which file do I edit" needs no index to look
    /// up. The `briefs/` folder is what tells them apart from the partials
    /// beside them (QBL-427); a store that wants to organise templates of its
    /// own in other folders still can — those are simply not the ones okena
    /// launches with.
    pub fn template_path(self) -> String {
        format!("{BRIEFS_DIR}/{}.md", self.id())
    }

    /// The variables okena fills for this flow.
    ///
    /// A template may use any subset. Using anything else renders verbatim and
    /// is reported (see [`super::render`]) rather than silently emptied.
    ///
    /// Several of these are pre-composed prose rather than raw values —
    /// `store_note`, `references`, `projects`, `description`. That is the cost
    /// of a renderer with no conditionals, and it is the right trade: a
    /// template stays a thing you can read straight through, and the branch
    /// that decides whether a store has referenced roots stays in Rust where
    /// it can be tested.
    pub const fn variables(self) -> &'static [&'static str] {
        match self {
            Flow::TaskStart => &[
                "key",
                "title",
                "url",
                "branch",
                "description",
                "projects",
                // What a coordinating agent said this share of the work is.
                // Empty for a session somebody started themselves.
                "note",
                // The rendered `task-verify` brief, resolved on its own so a
                // store can override either without the other.
                "verify",
                // The map entries, specs and knowledge picked at launch, as a
                // `context` block. Empty when none were.
                "context",
            ],
            Flow::TasksStart => &[
                // Every task's key, as one phrase: "QBL-1, QBL-2 and QBL-3".
                "key",
                // Each task with its link, branch, worktrees and description,
                // one `task-in-group` partial apiece.
                "tasks",
                "note",
                "verify",
                // The map entries, specs and knowledge picked at launch.
                "context",
            ],
            Flow::TaskVerify => &["key", "title"],
            Flow::TaskCoordinate => &[
                "key",
                "title",
                "description",
                // The coordinator's own branch, never one of its tasks'.
                "branch",
                "children",
                // Where it and its sub-agents work, and anything okena was
                // told to pass on.
                "projects",
                "note",
                "context",
            ],
            // `key` and `title` are the first picked task's; `tasks` lists
            // every picked task; `projects` the repos its agents will work in.
            // No `branch`: the coordinator has none.
            Flow::TasksCoordinate => &["key", "title", "tasks", "projects", "note", "context"],
            Flow::TaskBreakDown => &[
                "key",
                // The provider's own id, which is what `okena_create_task`
                // takes for `parent` — not the human key beside it.
                "parent_id",
                "title",
                "kind",
                "url",
                "description",
                "child_kind",
            ],
            Flow::TaskCreate => &["title", "kind", "container", "parent", "description"],
            // No `parent_id`: a refine rewrites the task itself, and its MCP
            // calls default to the task its session is linked to.
            Flow::TaskRefine => &["key", "title", "kind", "url", "description"],
            Flow::DocumentRefine => &[
                "request",
                // Relative to the root, as the user sees it in the tree.
                "file",
                // Absolute, where the agent edits it.
                "path",
                "root_path",
                // What kind of document it is, in words.
                "what",
                "context",
            ],
            Flow::SpecDraft => &[
                "idea",
                "change",
                "change_dir",
                "root_path",
                "store_note",
                "references",
                "context",
            ],
            Flow::KnowledgeDraft => &["request", "path", "what", "commit_note", "context"],
            Flow::FreeformDraft => &["request", "path", "context"],
            Flow::AgentSession => &["goal", "projects", "context"],
            // `summary` rather than `goal`: it is optional, and what it
            // describes is the extension, not the session.
            Flow::ExtensionBuild => &["summary", "projects", "context"],
            Flow::ProjectScan => &[
                "project", "path",     // The knowledge root the map goes into.
                "map_root", // Absolute path of the `project-map` SKILL.md to follow.
                "skill",
                // The starting point — update, repair, from docs, from code —
                // worded by the `scan-*` partial okena picked.
                "start",
            ],
            Flow::ProjectsScan => &[
                // Each repository with its path and where its map is.
                "projects", "skill",
            ],
            // A loop nudge (`pr` is `#123`, `number` is `123`). `checks`,
            // `log`, `missing` and `decision` are composed by the loop.
            Flow::LoopCiFailed => &["pr", "number", "url", "checks", "log"],
            Flow::LoopReview => &["pr", "number", "url", "count", "decision"],
            Flow::LoopConflict => &["pr", "number", "url", "base"],
            Flow::LoopBehind => &["pr", "number", "url", "base"],
            Flow::LoopNotDone => &["pr", "number", "url", "goal", "missing"],
            Flow::LoopStalled => &["pr", "number", "url", "goal", "missing", "minutes"],
            Flow::MachineSetup => &["machine", "destination", "probe", "repos"],
            Flow::Orchestrator => &[
                // This machine's name.
                "machine",
                // The autonomy mode (`observe`, `nudge`, `act`) and what it
                // allows, in words.
                "mode",
                "mode_rule",
                // Every project on this machine that is not a worktree, one
                // line each with its path.
                "projects",
                // What the person typed when opening it, as a block; usually
                // empty.
                "summary",
                // The map entries, specs and knowledge picked at launch.
                "context",
            ],
            Flow::SpecBuild => &[
                "title",
                // `Type: feature`, as a block; empty when not given.
                "kind",
                // The description typed, as a block.
                "description",
                // The sources, under the `spec-sources` partial; empty when
                // none were attached.
                "sources",
                "root_path",
                // How to run the process here: the `spec-build-skill` partial
                // when the repository has its own `/build`, else
                // `spec-build-cli`.
                "workflow",
                "context",
            ],
            Flow::TestEnvDetect => &[
                "project",
                // The main checkout's directory.
                "path",
                // `github.com/owner/name`, else the path.
                "repo",
                // What okena runs today, worded by Rust: the okena.yaml or
                // proposed config to improve, a guess, or nothing.
                "current",
                // The gold example, a whole okena.yaml.
                "example",
            ],
            Flow::SpecDetect => &[
                // The session's name, and its brief as a block.
                "session",
                "brief",
                // Its branches, touched files and PRs, one per line.
                "branches",
                "files",
                "prs",
                // The end of its agent's screen.
                "screen",
                // Open changes okena knows, and the person's Linear tickets,
                // one per line.
                "changes",
                "tickets",
            ],
            Flow::SessionToSpec => &[
                "session",
                // The session's id, for `okena_report_spec` on it.
                "session_id",
                // What it did: branches, commits, PRs, tickets, as blocks.
                "work",
                "root_path",
                // The repository's process: `spec-build-skill` or
                // `spec-build-cli`, as for `spec-build`.
                "workflow",
            ],
            Flow::SessionToTask => &[
                "session",
                "session_id",
                "work",
            ],
            Flow::ProjectVerify => &[
                // The Linear project, its page and its provider id (the
                // container a fix ticket goes in).
                "project",
                "url",
                "project_id",
                // The OpenSpec change it carries, or empty.
                "change",
                // The Verify ticket.
                "key",
                "title",
                // Every build ticket with its PR, one line each.
                "tickets",
                // Which QA round this is, and the last round's failures.
                "round",
                "previous",
            ],
            Flow::ProjectRunLead => &[
                // The Linear project, its page, and the OpenSpec change it
                // carries (the `project-run-change` partial, or empty).
                "project",
                "url",
                "change",
                // This machine, the repository the run builds in.
                "machine",
                "repo",
                // The PR goal each worker's loop carries it to, and how many
                // work at once.
                "goal",
                "max_parallel",
                // Every ticket of the run with its phase, one line each.
                "tickets",
                // What the lead may do with the orchestrator tools, in words.
                "mode_rule",
            ],
            Flow::WireframeCreate => &[
                // What to draw: the change's title, the ticket, or the goal.
                "title",
                // The work it is for — change, tickets, goal — as lines.
                "work",
                // What the person asked for, as a block, or empty.
                "note",
                // The change id, or empty.
                "change",
                // Where the screens go, relative to the checkout.
                "design_dir",
                // The `wireframe-relay` partial when the session is on another
                // machine, else empty.
                "relay",
            ],
        }
    }

    pub const fn all() -> &'static [Flow] {
        &[
            Flow::TaskStart,
            Flow::TasksStart,
            Flow::TaskVerify,
            Flow::TaskBreakDown,
            Flow::TaskCoordinate,
            Flow::TasksCoordinate,
            Flow::TaskCreate,
            Flow::TaskRefine,
            Flow::SpecDraft,
            Flow::KnowledgeDraft,
            Flow::FreeformDraft,
            Flow::DocumentRefine,
            Flow::AgentSession,
            Flow::ExtensionBuild,
            Flow::ProjectScan,
            Flow::ProjectsScan,
            Flow::LoopCiFailed,
            Flow::LoopReview,
            Flow::LoopConflict,
            Flow::LoopBehind,
            Flow::LoopNotDone,
            Flow::LoopStalled,
            Flow::MachineSetup,
            Flow::Orchestrator,
            Flow::SpecBuild,
            Flow::TestEnvDetect,
            Flow::SpecDetect,
            Flow::SessionToSpec,
            Flow::SessionToTask,
            Flow::ProjectVerify,
            Flow::ProjectRunLead,
            Flow::WireframeCreate,
        ]
    }

    /// The flow whose brief this one is rendered into, when it is never sent
    /// on its own. Such a flow leaves the reporting rule to its host, so the
    /// agent is not told it twice.
    pub const fn sent_within(self) -> Option<Flow> {
        match self {
            Flow::TaskVerify | Flow::ProjectVerify => Some(Flow::TaskStart),
            Flow::ProjectRunLead => Some(Flow::AgentSession),
            _ => None,
        }
    }

    /// A prompt run headless, whose answer okena reads from its output: it
    /// has no session to report from, so it is not told how.
    pub const fn is_headless(self) -> bool {
        matches!(self, Flow::SpecDetect)
    }

    /// Whether this is a message into a session that is already running,
    /// rather than the brief that opens one. A nudge leaves reporting out:
    /// the session's own brief already said it.
    pub const fn is_nudge(self) -> bool {
        matches!(
            self,
            Flow::LoopCiFailed
                | Flow::LoopReview
                | Flow::LoopConflict
                | Flow::LoopBehind
                | Flow::LoopNotDone
                | Flow::LoopStalled
        )
    }

    /// Read a `for:` value back. Case- and separator-insensitive, because
    /// `for: Task_Start` in someone's frontmatter means what it looks like.
    pub fn from_id(id: &str) -> Option<Flow> {
        let norm = |s: &str| s.trim().to_ascii_lowercase().replace('_', "-");
        let id = norm(id);
        Flow::all().iter().copied().find(|f| norm(f.id()) == id)
    }
}

impl fmt::Display for Flow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

#[cfg(test)]
mod tests {
    use super::Flow;
    use std::collections::BTreeSet;

    #[test]
    fn every_flow_has_a_distinct_id_and_path() {
        let ids: BTreeSet<&str> = Flow::all().iter().map(|f| f.id()).collect();
        assert_eq!(ids.len(), Flow::all().len(), "two flows share an id");
        let paths: BTreeSet<String> = Flow::all().iter().map(|f| f.template_path()).collect();
        assert_eq!(paths.len(), Flow::all().len());
    }

    #[test]
    fn an_id_round_trips() {
        for flow in Flow::all() {
            assert_eq!(Flow::from_id(flow.id()), Some(*flow), "{flow}");
        }
    }

    #[test]
    fn a_for_value_is_read_leniently() {
        // What people actually type in frontmatter.
        assert_eq!(Flow::from_id(" Task_Start "), Some(Flow::TaskStart));
        assert_eq!(Flow::from_id("SPEC-DRAFT"), Some(Flow::SpecDraft));
    }

    #[test]
    fn an_unknown_flow_is_not_invented() {
        // A typo in `for:` should be reportable, not silently accepted.
        assert_eq!(Flow::from_id("task-startt"), None);
        assert_eq!(Flow::from_id(""), None);
    }

    #[test]
    fn a_brief_lives_under_templates_briefs_named_for_its_flow() {
        assert_eq!(
            Flow::SpecDraft.template_path(),
            "templates/briefs/spec-draft.md"
        );
    }

    #[test]
    fn no_flow_declares_a_duplicate_variable() {
        for flow in Flow::all() {
            let set: BTreeSet<&&str> = flow.variables().iter().collect();
            assert_eq!(set.len(), flow.variables().len(), "{flow}");
        }
    }
}
