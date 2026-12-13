//! The Projects overview: one card per repository, no terminals.
//!
//! In okena every worktree and every agent session is a project of its own,
//! and a repository checked out on two machines is two projects, so a grid
//! of project columns shows one real repository many times over. This page
//! folds them back: a card per repository the window shows, whatever machines
//! it is on, leading with what needs you, then its agents on every machine
//! and its open pull requests. Clicking a card opens the repository as focus
//! mode does — its column with its terminals, this machine's checkout first —
//! and clicking a machine or agent row focuses that one.
//!
//! Hosted by the window, which decides when it shows
//! (`views/window/project_cards.rs`). Reads only the workspace mirror
//! the daemon keeps up to date, plus the GitHub login, asked of the local
//! daemon once, that tells your own pull requests apart. A listed pull
//! request's CI checks are read from its daemon when its chip opens, since
//! the list brings only their counts (as in the project info panel).

mod model;
mod render;

pub use model::{CardMembers, card_members};

use crate::views::project_info::{CiRollup, PrChecks};
use crate::workspace::focus::FocusManager;
use crate::workspace::state::{WindowId, Workspace};
use gpui::*;
use okena_core::api::ActionRequest;
use okena_terminal::TerminalsRegistry;
use okena_transport::remote_action::RemoteActionClient;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

pub struct ProjectsOverview {
    workspace: Entity<Workspace>,
    focus_manager: Entity<FocusManager>,
    window_id: WindowId,
    /// Read for whether an agent session's terminal is running here.
    terminals: TerminalsRegistry,
    /// The account the local daemon's `gh` is logged in as, once it answered.
    login: Option<String>,
    login_asked: bool,
    /// The page's size as last laid out, for how many columns of cards fit.
    bounds: Rc<RefCell<Bounds<Pixels>>>,
    scroll: ScrollHandle,
    /// The client of the daemon a project lives on, with the project's id
    /// there; set by the window. Without it a listed pull request's checks
    /// cannot be read.
    project_client: Option<ProjectClient>,
    /// The checks of listed pull requests, by repository id: read when a
    /// PR's CI chip opens, since the list itself brings only counts.
    pr_checks: HashMap<String, RepoPrChecks>,
    /// Cards whose older agents are shown, by repository id: the footer
    /// under a card's agents toggles it.
    expanded_agents: HashSet<String>,
    _observe: Subscription,
}

/// The client of the daemon that owns a project, and the project's id there.
pub type ProjectClient = Rc<dyn Fn(&str, &App) -> Option<(RemoteActionClient, String)>>;

/// One repository's listed pull requests' checks, as far as they were read.
#[derive(Default)]
pub(super) struct RepoPrChecks {
    pub(super) read: HashMap<u32, PrChecks>,
    /// Pull requests whose checks are being read now.
    pub(super) reading: HashSet<u32>,
}

impl ProjectsOverview {
    pub fn new(
        workspace: Entity<Workspace>,
        focus_manager: Entity<FocusManager>,
        window_id: WindowId,
        terminals: TerminalsRegistry,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe = cx.observe(&workspace, |_, _, cx| cx.notify());
        Self {
            workspace,
            focus_manager,
            window_id,
            terminals,
            login: None,
            login_asked: false,
            bounds: Rc::new(RefCell::new(Bounds::default())),
            scroll: ScrollHandle::new(),
            project_client: None,
            pr_checks: HashMap::new(),
            expanded_agents: HashSet::new(),
            _observe: observe,
        }
    }

    /// Hand over the local daemon's client, and ask it once who `gh` is
    /// logged in as. Until it answers, or if it cannot, nothing is "yours"
    /// and the pull requests from this repository's branches lead instead.
    pub fn set_client(&mut self, client: RemoteActionClient, cx: &mut Context<Self>) {
        if self.login_asked {
            return;
        }
        self.login_asked = true;
        cx.spawn(async move |this, cx| {
            let answer = crate::blocking::unblock(move || {
                client.post_action(ActionRequest::PullRequestsMine)
            })
            .await;
            let login = answer.ok().flatten().and_then(|v| {
                v["login"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            });
            let _ = this.update(cx, |this, cx| {
                this.login = login;
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether the page still wants a client.
    pub fn wants_client(&self) -> bool {
        !self.login_asked
    }

    /// Whether the page still wants a way to reach each project's daemon.
    pub fn wants_project_client(&self) -> bool {
        self.project_client.is_none()
    }

    /// Hand over how to reach the daemon a project lives on, for reading a
    /// listed pull request's checks.
    pub fn set_project_client(&mut self, client: ProjectClient) {
        self.project_client = Some(client);
    }

    /// Read one listed pull request's checks from the repository's daemon:
    /// its CI chip just opened, or the list's rollup moved past the checks
    /// read. Checks already shown stay up while the read runs.
    ///
    /// `read_for` is the list's rollup of the pull request as it stands now.
    fn read_pr_checks(
        &mut self,
        repo_id: String,
        number: u32,
        read_for: CiRollup,
        cx: &mut Context<Self>,
    ) {
        let Some((client, project_id)) = self
            .project_client
            .as_ref()
            .and_then(|resolve| resolve(&repo_id, cx))
        else {
            self.pr_checks
                .entry(repo_id)
                .or_default()
                .read
                .insert(number, PrChecks::Failed);
            cx.notify();
            return;
        };
        let repo = self.pr_checks.entry(repo_id.clone()).or_default();
        if !repo.reading.insert(number) {
            return;
        }
        if !matches!(repo.read.get(&number), Some(PrChecks::Loaded { .. })) {
            repo.read.insert(number, PrChecks::Loading);
            cx.notify();
        }
        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || {
                client
                    .post_action(ActionRequest::GitPrChecks { project_id, number })
                    .and_then(|value| {
                        serde_json::from_value::<Option<okena_core::api::CiCheckSummary>>(
                            value.unwrap_or_default(),
                        )
                        .map_err(|e| e.to_string())
                    })
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                let repo = this.pr_checks.entry(repo_id).or_default();
                repo.reading.remove(&number);
                let read = match result {
                    Ok(summary) => PrChecks::Loaded {
                        checks: summary.map(|s| s.checks).unwrap_or_default(),
                        read_for,
                    },
                    Err(e) => {
                        log::warn!(
                            "[projects-overview] could not read the checks of #{number}: {e}"
                        );
                        // Checks read earlier are better than none; not read
                        // again until the list moves on.
                        if let Some(PrChecks::Loaded { read_for: held, .. }) =
                            repo.read.get_mut(&number)
                        {
                            *held = read_for;
                            return;
                        }
                        PrChecks::Failed
                    }
                };
                repo.read.insert(number, read);
                cx.notify();
            });
        })
        .detach();
    }

    /// Open a repository as focus mode does: it and its worktrees, in
    /// columns with their terminals.
    fn open_project(&mut self, project_id: String, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        let window_id = self.window_id;
        self.focus_manager.update(cx, |fm, cx| {
            workspace.update(cx, |ws, cx| {
                ws.set_focused_project(fm, window_id, Some(project_id), cx);
            });
            cx.notify();
        });
        cx.notify();
    }

    /// Focus one worktree or agent session on its own.
    fn open_checkout(&mut self, project_id: String, cx: &mut Context<Self>) {
        crate::views::components::project_nav::focus_project(
            &self.workspace,
            &self.focus_manager,
            self.window_id,
            &project_id,
            cx,
        );
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    // Not `use super::*`: the gpui glob would shadow `#[test]` with
    // `gpui::test`, which expands into itself forever.
    use super::ProjectsOverview;
    use crate::theme::{AppTheme, GlobalTheme, ThemeMode};
    use crate::workspace::focus::FocusManager;
    use crate::workspace::state::{LayoutNode, ProjectData, WindowId, Workspace, WorkspaceData};
    use gpui::AppContext as _;
    use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext, px, size};
    use okena_terminal::TerminalsRegistry;

    fn project(json: serde_json::Value) -> ProjectData {
        serde_json::from_value(json).unwrap()
    }

    /// Two repositories; the first with a worktree and an agent session
    /// working in it, each with a terminal, the session recently active.
    fn data() -> WorkspaceData {
        let terminal = |id: &str| {
            let mut node = LayoutNode::new_terminal();
            if let LayoutNode::Terminal { terminal_id, .. } = &mut node {
                *terminal_id = Some(id.to_string());
            }
            Some(node)
        };
        let mut widgets = project(serde_json::json!({
            "id": "r1", "name": "widgets", "path": "/src/widgets", "worktree_ids": ["w1"],
        }));
        widgets.layout = terminal("t-r1");
        let mut gadgets = project(serde_json::json!({
            "id": "r2", "name": "gadgets", "path": "/src/gadgets",
        }));
        gadgets.layout = terminal("t-r2");
        let mut wt = project(serde_json::json!({
            "id": "w1", "name": "widgets-feat", "path": "/wt/w1",
            "worktree_info": {
                "parent_project_id": "r1",
                "worktree_path": "/wt/w1",
                "branch_name": "feat/a",
            },
        }));
        wt.layout = terminal("t-w1");
        let mut agent = project(serde_json::json!({
            "id": "s1", "name": "agent one", "path": "/wt/w1",
            "custom_session": "Tidy the widgets",
        }));
        agent.layout = terminal("t-s1");
        // Nothing runs in the test, so the session is stopped: active just
        // now, it is a recent agent the card lists rather than an older one
        // behind its footer.
        agent.last_activity_at = Some(okena_ui::ago::now_millis());

        let mut data = WorkspaceData::empty();
        data.project_order = ["r1", "r2", "w1", "s1"].map(String::from).to_vec();
        data.projects = vec![widgets, gadgets, wt, agent];
        data
    }

    fn page(cx: &mut TestAppContext) -> (Entity<FocusManager>, &mut VisualTestContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            let theme = cx.new(|_| AppTheme::new(ThemeMode::Dark, true));
            cx.set_global(GlobalTheme(theme));
            cx.set_global(okena_ui::theme::GlobalThemeProvider(crate::theme::theme));
        });
        let workspace = cx.new(|_| Workspace::new(data()));
        let focus_manager = cx.new(|_| FocusManager::new());
        let terminals = TerminalsRegistry::default();
        let fm = focus_manager.clone();
        let (_page, vcx) = cx.add_window_view(move |_, cx| {
            ProjectsOverview::new(workspace, fm, WindowId::Main, terminals, cx)
        });
        vcx.simulate_resize(size(px(1000.0), px(800.0)));
        vcx.run_until_parked();
        // The column count follows the width the page was last laid out at,
        // one frame later; draw that frame.
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
        (focus_manager, vcx)
    }

    #[gpui::test]
    fn a_card_per_repository_and_no_terminals(cx: &mut TestAppContext) {
        let (_fm, vcx) = page(cx);
        assert!(vcx.debug_bounds("projects-overview").is_some());
        assert!(vcx.debug_bounds("project-card-r1").is_some());
        assert!(vcx.debug_bounds("project-card-r2").is_some());
        // The worktree and the session are no cards of their own: the
        // session is a row on its repository's card, the worktree not even
        // that (its branch's pull request is in the card's list).
        assert!(vcx.debug_bounds("project-card-w1").is_none());
        assert!(vcx.debug_bounds("project-card-s1").is_none());
        assert!(vcx.debug_bounds("project-card-worktree-w1").is_none());
        assert!(vcx.debug_bounds("project-card-agent-s1").is_some());
        // Nothing a project column draws: no start page, no info panel.
        assert!(vcx.debug_bounds("start-terminal-btn").is_none());
        assert!(vcx.debug_bounds("project-column-info").is_none());
    }

    #[gpui::test]
    fn clicking_a_card_focuses_its_project(cx: &mut TestAppContext) {
        let (fm, vcx) = page(cx);
        let card = vcx
            .debug_bounds("project-card-r2")
            .expect("the gadgets card");
        vcx.simulate_click(card.center(), Modifiers::default());
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let fm = fm.read(cx);
            assert_eq!(fm.focused_project_id().map(String::as_str), Some("r2"));
            assert!(
                !fm.is_focus_individual(),
                "the repository opens with its worktrees"
            );
        });
    }

    #[gpui::test]
    fn clicking_an_agent_row_focuses_that_session(cx: &mut TestAppContext) {
        let (fm, vcx) = page(cx);
        let row = vcx
            .debug_bounds("project-card-agent-s1")
            .expect("the agent row");
        vcx.simulate_click(row.center(), Modifiers::default());
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert_eq!(
                fm.read(cx).focused_project_id().map(String::as_str),
                Some("s1")
            );
        });
    }
}
