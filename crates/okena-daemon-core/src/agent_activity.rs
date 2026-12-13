//! What each agent is doing, decided next to its PTY.
//!
//! Clients used to guess this from a pane view's idle loop, which only ran for
//! a mounted pane, was off by default and almost never fired for an agent. The
//! daemon now keeps every agent terminal's signals and resolves them with
//! [`okena_core::agent_activity::resolve`]; clients read the result from
//! `ApiProject::agent_activity`, so an agent no pane shows — or one on a remote
//! daemon — updates like any other.
//!
//! Signals arrive from three places:
//!
//! * the command loop — native hook events (`ActionRequest::AgentHookEvent`);
//! * the PTY loop — bells and OSC notifications;
//! * the terminals themselves — last input and last output, read on refresh.
//!
//! [`run_agent_activity_poll`] re-resolves on a short tick, since going quiet
//! is itself a signal, and at once when a hook event arrives. It bumps
//! `state_version` only when an activity changed.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use okena_core::agent_activity::{
    AgentActivity, AgentHookEvent, AgentSignals, Report, report_is_stale, resolve,
};
use okena_hooks::{HookMonitor, HookRunner};
use okena_terminal::TerminalsRegistry;
use okena_terminal::backend::TerminalBackend;
use okena_workspace::context::WorkspaceCx;
use okena_workspace::state::Workspace;
use parking_lot::Mutex;
use tokio::sync::{Notify, watch};

use crate::workspace_cx::DaemonWorkspaceCx;

/// How often activity is re-resolved without a hook event to prompt it. Short
/// against [`okena_core::agent_activity::QUIET_PERIOD_MS`], so an agent that
/// went quiet shows as waiting soon after.
const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// The signals that arrive as events rather than being read off a terminal.
#[derive(Clone, Copy, Debug, Default)]
struct Received {
    native: Option<(AgentHookEvent, u64)>,
    attention_at: Option<u64>,
}

/// Every agent terminal's signals, and the activity last published for each.
#[derive(Default)]
pub struct AgentActivityTracker {
    /// By terminal id. Kept for any live terminal: whether it runs an agent is
    /// decided on refresh, since a title can change.
    received: Mutex<HashMap<String, Received>>,
    /// Terminal id → activity, for terminals running an agent.
    published: Mutex<HashMap<String, AgentActivity>>,
    /// Wakes the poll when a hook event arrives, so it shows without waiting
    /// for the next tick.
    wake: Notify,
    /// The foreground process of each session pane that is not the session's
    /// agent pane, by terminal id, as last probed off the loop
    /// ([`probe_pane_foregrounds`]). How an agent typed into a split of a
    /// session is told apart from a shell.
    foreground: Mutex<HashMap<String, String>>,
}

impl AgentActivityTracker {
    /// Record a lifecycle event the agent in `terminal_id` fired.
    pub fn record_hook_event(&self, terminal_id: &str, event: AgentHookEvent) {
        self.received
            .lock()
            .entry(terminal_id.to_string())
            .or_default()
            .native = Some((event, unix_millis()));
        self.wake.notify_one();
    }

    /// Record a bell or OSC notification from `terminal_id`.
    pub fn record_attention(&self, terminal_id: &str) {
        self.received
            .lock()
            .entry(terminal_id.to_string())
            .or_default()
            .attention_at = Some(unix_millis());
    }

    /// Terminal id → activity, as last published.
    pub fn activities(&self) -> HashMap<String, AgentActivity> {
        self.published.lock().clone()
    }

    /// Replace the probed foreground processes of session panes.
    pub fn set_foregrounds(&self, foreground: HashMap<String, String>) {
        *self.foreground.lock() = foreground;
    }

    /// Re-resolve every agent terminal, and clear the question and suggestions
    /// of any agent answered since it reported. Returns whether any activity
    /// changed.
    pub fn refresh(
        &self,
        workspace: &Mutex<Workspace>,
        terminals: &TerminalsRegistry,
        cx: &mut impl WorkspaceCx,
    ) -> bool {
        let now = unix_millis();
        // Out of the registry first, so its lock is never held with the
        // workspace's — the PTY loop takes them in the other order.
        let live: HashMap<String, Arc<okena_terminal::terminal::Terminal>> = terminals
            .lock()
            .iter()
            .map(|(id, terminal)| (id.clone(), terminal.clone()))
            .collect();
        let received = {
            let mut received = self.received.lock();
            received.retain(|id, _| live.contains_key(id));
            received.clone()
        };

        let foreground = self.foreground.lock().clone();
        let mut next = HashMap::new();
        // Sessions whose own report was answered, and panes whose pane
        // agent's report was: (project, terminal).
        let mut answered: Vec<String> = Vec::new();
        let mut answered_panes: Vec<(String, String)> = Vec::new();
        // Pane reports whose pane is gone: (project, terminal).
        let mut gone_panes: Vec<(String, String)> = Vec::new();
        {
            let ws = workspace.lock();
            for project in ws.projects() {
                let Some(layout) = project.layout.as_ref() else {
                    continue;
                };
                let agent = project.agent.as_ref();
                let session = project.is_any_agent_session();
                let layout_terminals = layout.collect_terminal_ids();
                if let Some(a) = agent {
                    for terminal_id in a.panes.keys() {
                        if !layout_terminals.contains(terminal_id) {
                            gone_panes.push((project.id.clone(), terminal_id.clone()));
                        }
                    }
                }

                // Which panes run an agent, and which one is the session's.
                let mut commands: HashMap<String, String> = HashMap::new();
                for terminal_id in &layout_terminals {
                    let Some(terminal) = live.get(terminal_id) else {
                        continue;
                    };
                    let title = terminal.title();
                    let by_launch = project.terminal_agent(terminal_id, title.as_deref());
                    let command = if session && !layout.is_agent_terminal(terminal_id) {
                        let reported = project
                            .agent_sessions
                            .get(terminal_id)
                            .map(|s| s.agent.clone())
                            .or_else(|| terminal.agent_session().map(|s| s.agent));
                        okena_core::agents::detect_pane_agent(&okena_core::agents::PaneSignals {
                            by_launch: by_launch.as_deref(),
                            foreground: foreground.get(terminal_id).map(String::as_str),
                            reported_agent: reported.as_deref(),
                            has_status: terminal.agent_status().is_some(),
                        })
                    } else {
                        by_launch
                    };
                    if let Some(command) = command {
                        commands.insert(terminal_id.clone(), command);
                    }
                }
                let split = project.pane_split(|t| commands.contains_key(t));

                for terminal_id in &layout_terminals {
                    let (Some(terminal), Some(command)) =
                        (live.get(terminal_id), commands.get(terminal_id))
                    else {
                        continue;
                    };
                    // The session's report is its own agent's; a pane agent
                    // has its own, or none.
                    let lead = !session || split.lead.as_deref() == Some(terminal_id.as_str());
                    let pane = (!lead)
                        .then(|| agent.and_then(|a| a.panes.get(terminal_id)))
                        .flatten();
                    let report = if lead {
                        agent.and_then(|a| {
                            a.state.map(|state| Report {
                                state,
                                reported_at: a.reported_at,
                            })
                        })
                    } else {
                        pane.and_then(|p| {
                            p.state.map(|state| Report {
                                state,
                                reported_at: p.reported_at,
                            })
                        })
                    };
                    let r = received.get(terminal_id).copied().unwrap_or_default();
                    let output_ago = terminal.last_output_time().elapsed().as_millis() as u64;
                    let signals = AgentSignals {
                        native: screen_needs_input(command, terminal)
                            .then_some((AgentHookEvent::NeedsInput, now))
                            .or(r.native),
                        attention_at: r.attention_at,
                        input_at: terminal.last_input_at(),
                        output_at: Some(now.saturating_sub(output_ago)),
                    };
                    next.insert(terminal_id.clone(), resolve(true, &signals, report, now));

                    if lead {
                        let asks_something = agent.is_some_and(|a| {
                            a.state.is_some() || a.question.is_some() || !a.suggestions.is_empty()
                        });
                        if asks_something
                            && report_is_stale(agent.and_then(|a| a.reported_at), signals.input_at)
                            && !answered.contains(&project.id)
                        {
                            answered.push(project.id.clone());
                        }
                    } else if let Some(pane) = pane
                        && (pane.state.is_some() || pane.question.is_some())
                        && report_is_stale(pane.reported_at, signals.input_at)
                    {
                        answered_panes.push((project.id.clone(), terminal_id.clone()));
                    }
                }
            }
        }

        if !answered.is_empty() || !answered_panes.is_empty() || !gone_panes.is_empty() {
            let mut ws = workspace.lock();
            for project_id in &answered {
                if let Some(agent) = ws
                    .data
                    .projects
                    .iter_mut()
                    .find(|p| &p.id == project_id)
                    .and_then(|p| p.agent.as_mut())
                {
                    // The status line stays: it is still the last thing it said.
                    agent.state = None;
                    agent.question = None;
                    agent.suggestions.clear();
                }
            }
            for (project_id, terminal_id) in &answered_panes {
                if let Some(pane) = ws
                    .data
                    .projects
                    .iter_mut()
                    .find(|p| &p.id == project_id)
                    .and_then(|p| p.agent.as_mut())
                    .and_then(|a| a.panes.get_mut(terminal_id))
                {
                    pane.state = None;
                    pane.question = None;
                }
            }
            for (project_id, terminal_id) in &gone_panes {
                if let Some(agent) = ws
                    .data
                    .projects
                    .iter_mut()
                    .find(|p| &p.id == project_id)
                    .and_then(|p| p.agent.as_mut())
                {
                    agent.panes.remove(terminal_id);
                }
            }
            ws.notify_data(cx);
        }

        let mut published = self.published.lock();
        if *published == next {
            false
        } else {
            *published = next;
            true
        }
    }
}

/// Whether `command`'s screen shows it waiting on a permission answer, for an
/// agent whose prompt okena can read off the screen: OpenCode's. Its status
/// plugin reports the same through `agent-event`; this covers a launch without
/// it (injection off, or a plugin that failed to load).
fn screen_needs_input(command: &str, terminal: &okena_terminal::terminal::Terminal) -> bool {
    command == "opencode" && okena_core::opencode::screen_asks_permission(&terminal.visible_text())
}

/// Keep agent activity current until the daemon shuts down.
///
/// Must run on the daemon's `LocalSet`, like the other reactor tasks.
#[allow(clippy::too_many_arguments)]
pub async fn run_agent_activity_poll(
    tracker: Arc<AgentActivityTracker>,
    workspace: Arc<Mutex<Workspace>>,
    terminals: TerminalsRegistry,
    backend: Arc<dyn TerminalBackend>,
    workspace_tick: watch::Sender<u64>,
    hook_runner: Option<HookRunner>,
    hook_monitor: Option<HookMonitor>,
    state_version: watch::Sender<u64>,
) {
    let mut last_probe: Option<std::time::Instant> = None;
    let mut probing: Option<tokio::task::JoinHandle<HashMap<String, String>>> = None;
    loop {
        tokio::select! {
            _ = tokio::time::sleep(POLL_INTERVAL) => {}
            _ = tracker.wake.notified() => {}
        }
        // The panes' foreground processes, probed off the loop: under tmux a
        // probe forks it.
        if probing.as_ref().is_some_and(|task| task.is_finished())
            && let Some(task) = probing.take()
            && let Ok(found) = task.await
        {
            tracker.set_foregrounds(found);
        }
        if probing.is_none() && last_probe.is_none_or(|at| at.elapsed() >= FOREGROUND_INTERVAL) {
            last_probe = Some(std::time::Instant::now());
            let candidates = pane_candidates(&workspace.lock());
            let backend = backend.clone();
            probing = Some(tokio::task::spawn_blocking(move || {
                probe_pane_foregrounds(&candidates, backend.as_ref())
            }));
        }
        let mut cx = DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);
        if tracker.refresh(&workspace, &terminals, &mut cx) {
            state_version.send_modify(|v| *v += 1);
        }
    }
}

/// How often the foreground processes of session panes are probed.
const FOREGROUND_INTERVAL: Duration = Duration::from_secs(2);

/// The panes of agent sessions that are not their session's agent pane: where
/// someone may have opened an agent of their own.
fn pane_candidates(ws: &Workspace) -> Vec<String> {
    ws.projects()
        .iter()
        .filter(|p| p.is_any_agent_session() && !p.is_closed())
        .filter_map(|p| p.layout.as_ref())
        .flat_map(|layout| {
            layout
                .collect_terminal_ids()
                .into_iter()
                .filter(|t| !layout.is_agent_terminal(t))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The name of the foreground process in each of `terminals`, where there is
/// one. Blocking: run on the blocking pool.
fn probe_pane_foregrounds(
    terminals: &[String],
    backend: &dyn TerminalBackend,
) -> HashMap<String, String> {
    terminals
        .iter()
        .filter_map(|t| {
            let pid = backend.get_foreground_shell_pid(t)?;
            Some((t.clone(), okena_terminal::terminal::foreground_command(pid)?))
        })
        .collect()
}

fn unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::AgentActivityTracker;
    use crate::test_support::{StubTransport, empty_workspace_data};
    use crate::workspace_cx::DaemonWorkspaceCx;
    use okena_core::agent_activity::{AgentActivity, AgentHookEvent};
    use okena_core::harness::{AgentSessionState, AgentState, AgentSuggestion};
    use okena_terminal::TerminalsRegistry;
    use okena_terminal::shell_config::ShellType;
    use okena_terminal::terminal::{Terminal, TerminalSize};
    use okena_workspace::state::{LayoutNode, ProjectData, Workspace};
    use parking_lot::Mutex;
    use std::sync::Arc;
    use tokio::sync::watch;

    /// An agent session running `command` in terminal `t1`. Not open in any
    /// pane: the daemon has none.
    fn session(command: &str) -> ProjectData {
        let mut project: ProjectData = serde_json::from_value(serde_json::json!({
            "id": "s1", "name": "session", "path": "/tmp", "custom_session": "do the thing",
        }))
        .expect("project");
        project.layout = Some(LayoutNode::Terminal {
            terminal_id: Some("t1".into()),
            minimized: false,
            detached: false,
            shell_type: ShellType::Custom {
                path: command.into(),
                args: Vec::new(),
            },
            zoom_level: 1.0,
            agent: false,
            pending_agent_resume: None,
            start_page: None,
        });
        project
    }

    struct Fixture {
        tracker: AgentActivityTracker,
        workspace: Mutex<Workspace>,
        terminals: TerminalsRegistry,
        terminal: Arc<Terminal>,
        tick: watch::Sender<u64>,
    }

    impl Fixture {
        fn new(project: ProjectData) -> Self {
            let mut data = empty_workspace_data();
            data.project_order.push(project.id.clone());
            data.projects.push(project);
            let terminal = Arc::new(Terminal::new(
                "t1".into(),
                TerminalSize {
                    cols: 80,
                    rows: 24,
                    cell_width: 8.0,
                    cell_height: 16.0,
                },
                Arc::new(StubTransport),
                "/tmp".into(),
            ));
            let terminals: TerminalsRegistry = Arc::new(Mutex::new(Default::default()));
            terminals.lock().insert("t1".into(), terminal.clone());
            Self {
                tracker: AgentActivityTracker::default(),
                workspace: Mutex::new(Workspace::new(data)),
                terminals,
                terminal,
                tick: watch::channel(0u64).0,
            }
        }

        fn refresh(&self) -> Option<AgentActivity> {
            let mut cx = DaemonWorkspaceCx::new(&self.tick, &None, &None);
            self.tracker
                .refresh(&self.workspace, &self.terminals, &mut cx);
            self.tracker.activities().get("t1").copied()
        }

        fn agent(&self) -> Option<AgentSessionState> {
            self.workspace
                .lock()
                .project("s1")
                .and_then(|p| p.agent.clone())
        }
    }

    /// Enough that two stamps taken either side of it differ.
    fn tick() {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    #[test]
    fn opencodes_permission_prompt_on_screen_needs_input() {
        let f = Fixture::new(session("opencode"));
        f.tracker
            .record_hook_event("t1", AgentHookEvent::TurnStarted);
        assert_eq!(f.refresh(), Some(AgentActivity::Working));
        f.terminal.process_output(
            b"\x1b[2J\x1b[H Permission required\r\n Edit src/main.rs\r\n Allow once   Always allow   Reject\r\n",
        );
        assert_eq!(f.refresh(), Some(AgentActivity::NeedsInput));
        // Answered: the prompt is gone and the last report stands again.
        f.terminal.process_output(b"\x1b[2J\x1b[H working\r\n");
        assert_eq!(f.refresh(), Some(AgentActivity::Working));
    }

    #[test]
    fn another_agents_screen_is_not_read_for_opencodes_prompt() {
        let f = Fixture::new(session("claude"));
        f.tracker
            .record_hook_event("t1", AgentHookEvent::TurnStarted);
        f.terminal
            .process_output(b"Permission required\r\nAllow once Always allow Reject\r\n");
        assert_eq!(f.refresh(), Some(AgentActivity::Working));
    }

    #[test]
    fn hook_events_decide_what_the_agent_is_doing() {
        let f = Fixture::new(session("claude"));
        for (event, expected) in [
            (AgentHookEvent::TurnStarted, AgentActivity::Working),
            (AgentHookEvent::NeedsInput, AgentActivity::NeedsInput),
            (AgentHookEvent::ToolActivity, AgentActivity::Working),
            (AgentHookEvent::TurnEnded, AgentActivity::Waiting),
        ] {
            f.tracker.record_hook_event("t1", event);
            assert_eq!(f.refresh(), Some(expected), "after {event:?}");
        }
    }

    #[test]
    fn only_a_change_is_reported() {
        let f = Fixture::new(session("claude"));
        f.tracker
            .record_hook_event("t1", AgentHookEvent::TurnStarted);
        let mut cx = DaemonWorkspaceCx::new(&f.tick, &None, &None);
        assert!(f.tracker.refresh(&f.workspace, &f.terminals, &mut cx));
        f.tracker
            .record_hook_event("t1", AgentHookEvent::ToolActivity);
        assert!(
            !f.tracker.refresh(&f.workspace, &f.terminals, &mut cx),
            "working → working is no change for clients to resync on"
        );
    }

    #[test]
    fn a_report_says_why_a_finished_turn_stopped() {
        let mut project = session("claude");
        project.agent = Some(AgentSessionState {
            status: Some("PR ready".into()),
            state: Some(AgentState::ReadyForReview),
            reported_at: Some(super::unix_millis()),
            ..Default::default()
        });
        let f = Fixture::new(project);
        tick();
        f.tracker.record_hook_event("t1", AgentHookEvent::TurnEnded);
        assert_eq!(f.refresh(), Some(AgentActivity::ReadyForReview));
    }

    #[test]
    fn typing_a_reply_clears_the_question_and_the_agent_works_again() {
        let mut project = session("claude");
        project.agent = Some(AgentSessionState {
            status: Some("waiting on you".into()),
            state: Some(AgentState::NeedsInput),
            question: Some("Which database?".into()),
            suggestions: vec![AgentSuggestion {
                label: "Postgres".into(),
                instruction: "Use Postgres".into(),
            }],
            reported_at: Some(super::unix_millis()),
            ..Default::default()
        });
        let f = Fixture::new(project);
        tick();
        f.tracker.record_hook_event("t1", AgentHookEvent::TurnEnded);
        assert_eq!(f.refresh(), Some(AgentActivity::NeedsInput));
        assert!(f.agent().and_then(|a| a.question).is_some());

        tick();
        f.terminal.send_input("Postgres\r");
        // The agent echoes and starts on it.
        f.terminal.process_output(b"Postgres\r\n");
        assert_eq!(f.refresh(), Some(AgentActivity::Working));
        let agent = f.agent().expect("agent state");
        assert_eq!(agent.state, None);
        assert_eq!(agent.question, None);
        assert!(agent.suggestions.is_empty());
        assert_eq!(agent.status.as_deref(), Some("waiting on you"));
    }

    #[test]
    fn focusing_the_pane_does_not_answer_the_agent() {
        let mut project = session("claude");
        project.agent = Some(AgentSessionState {
            state: Some(AgentState::NeedsInput),
            question: Some("Which database?".into()),
            reported_at: Some(super::unix_millis()),
            ..Default::default()
        });
        let f = Fixture::new(project);
        tick();
        f.terminal.send_bytes(b"\x1b[I");
        f.refresh();
        assert!(f.agent().and_then(|a| a.question).is_some());
    }

    #[test]
    fn a_bell_from_an_agent_without_hooks_needs_input() {
        let f = Fixture::new(session("aider"));
        f.tracker.record_attention("t1");
        assert_eq!(f.refresh(), Some(AgentActivity::NeedsInput));
    }

    #[test]
    fn an_agent_without_hooks_is_working_while_it_writes() {
        let f = Fixture::new(session("copilot"));
        f.terminal.process_output(b"thinking...");
        assert_eq!(f.refresh(), Some(AgentActivity::Working));
    }

    #[test]
    fn a_plain_shell_has_no_agent_activity() {
        let f = Fixture::new(session("/bin/zsh"));
        f.tracker
            .record_hook_event("t1", AgentHookEvent::NeedsInput);
        assert_eq!(f.refresh(), None);
    }

    #[test]
    fn an_exited_agent_drops_out() {
        let f = Fixture::new(session("claude"));
        f.tracker
            .record_hook_event("t1", AgentHookEvent::TurnStarted);
        assert_eq!(f.refresh(), Some(AgentActivity::Working));
        f.terminals.lock().remove("t1");
        assert_eq!(f.refresh(), None);
        assert!(f.tracker.received.lock().is_empty());
    }

    /// A session whose agent runs `claude` in its agent pane `t1`, with a
    /// split `t2` on the default shell beside it.
    fn session_with_a_split() -> ProjectData {
        let mut project = session("claude");
        let pane = |id: &str, agent: bool, shell: ShellType| LayoutNode::Terminal {
            terminal_id: Some(id.into()),
            minimized: false,
            detached: false,
            shell_type: shell,
            zoom_level: 1.0,
            agent,
            pending_agent_resume: None,
            start_page: None,
        };
        project.layout = Some(LayoutNode::Split {
            direction: okena_core::types::SplitDirection::Horizontal,
            sizes: vec![50.0, 50.0],
            children: vec![
                pane(
                    "t1",
                    true,
                    ShellType::Custom {
                        path: "claude".into(),
                        args: Vec::new(),
                    },
                ),
                pane("t2", false, ShellType::Default),
            ],
        });
        project
    }

    fn with_second_terminal(f: &Fixture) -> Arc<Terminal> {
        let terminal = Arc::new(Terminal::new(
            "t2".into(),
            TerminalSize {
                cols: 80,
                rows: 24,
                cell_width: 8.0,
                cell_height: 16.0,
            },
            Arc::new(StubTransport),
            "/tmp".into(),
        ));
        f.terminals.lock().insert("t2".into(), terminal.clone());
        terminal
    }

    #[test]
    fn an_agent_typed_into_a_split_of_a_session_is_an_agent_of_its_own() {
        let mut project = session_with_a_split();
        project.agent = Some(AgentSessionState {
            state: Some(AgentState::NeedsInput),
            question: Some("Which database?".into()),
            reported_at: Some(super::unix_millis()),
            ..Default::default()
        });
        let f = Fixture::new(project);
        with_second_terminal(&f);
        f.refresh();
        assert_eq!(
            f.tracker.activities().get("t2"),
            None,
            "a shell in a split is not an agent"
        );

        f.tracker
            .set_foregrounds([("t2".to_string(), "claude".to_string())].into());
        tick();
        f.tracker.record_hook_event("t1", AgentHookEvent::TurnEnded);
        f.tracker.record_hook_event("t2", AgentHookEvent::TurnEnded);
        assert_eq!(f.refresh(), Some(AgentActivity::NeedsInput));
        let split = f.tracker.activities().get("t2").copied();
        assert!(split.is_some(), "the split's claude is an agent");
        assert_ne!(
            split,
            Some(AgentActivity::NeedsInput),
            "the session's question is its own agent's, not the split's"
        );
    }

    #[test]
    fn a_pane_agent_is_read_by_its_own_report_and_answered_by_its_own_input() {
        let mut project = session_with_a_split();
        let mut agent = AgentSessionState::default();
        agent.panes.insert(
            "t2".into(),
            okena_core::harness::PaneAgentReport {
                status: Some("asking".into()),
                state: Some(AgentState::NeedsInput),
                question: Some("Ship it?".into()),
                reported_at: Some(super::unix_millis()),
            },
        );
        project.agent = Some(agent);
        let f = Fixture::new(project);
        let split = with_second_terminal(&f);
        f.tracker
            .set_foregrounds([("t2".to_string(), "claude".to_string())].into());
        tick();
        f.tracker.record_hook_event("t1", AgentHookEvent::TurnEnded);
        f.tracker.record_hook_event("t2", AgentHookEvent::TurnEnded);
        f.refresh();
        assert_eq!(
            f.tracker.activities().get("t2").copied(),
            Some(AgentActivity::NeedsInput)
        );
        assert_ne!(f.refresh(), Some(AgentActivity::NeedsInput), "not the session's");

        tick();
        split.send_input("yes\r");
        split.process_output(b"yes\r\n");
        f.refresh();
        let pane = f
            .agent()
            .and_then(|a| a.panes.get("t2").cloned())
            .expect("the pane's report");
        assert_eq!(pane.question, None);
        assert_eq!(pane.state, None);
        assert_eq!(pane.status.as_deref(), Some("asking"));
    }

    #[test]
    fn a_closed_panes_report_is_dropped() {
        let mut project = session("claude");
        let mut agent = AgentSessionState::default();
        agent
            .panes
            .insert("gone".into(), okena_core::harness::PaneAgentReport::default());
        project.agent = Some(agent);
        let f = Fixture::new(project);
        f.refresh();
        assert!(f.agent().expect("agent").panes.is_empty());
    }
}
