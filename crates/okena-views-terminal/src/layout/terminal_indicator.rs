//! Shared presentation for a pane's tab, sidebar entry and title bars.
use gpui::prelude::*;
use gpui::*;
use gpui_component::{h_flex, tooltip::Tooltip, v_flex};
use okena_core::{
    agent_session::is_uuid_like,
    agent_status::{AgentLifecycle, AgentStatus, display_snippet},
    shell::ShellType,
    theme::ThemeColors,
};
use okena_terminal::terminal::Terminal;
use okena_workspace::{
    recovery_hooks::Check,
    remote_sync::AgentRecovery,
    state::{LayoutNode, Workspace},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Terminal,
    Codex,
    Claude,
    Other,
}

impl Kind {
    fn reported(id: &str) -> Self {
        match id {
            "codex" => Self::Codex,
            "claude-code" | "claude" => Self::Claude,
            "other-agent" => Self::Other,
            _ => Self::Terminal,
        }
    }

    // Program launches are projected as Custom in the desktop's layout.
    // Never infer an agent from titles, arguments or a shell command string.
    fn direct(shell: &ShellType) -> Option<Self> {
        let (ShellType::Program { path, .. } | ShellType::Custom { path, .. }) = shell else {
            return None;
        };
        let name = path.rsplit(['/', '\\']).next()?;
        match name.to_ascii_lowercase().as_str() {
            // npm installs the Windows launchers as `.cmd`.
            "codex" | "codex.exe" | "codex.cmd" => Some(Self::Codex),
            "claude" | "claude.exe" | "claude.cmd" => Some(Self::Claude),
            _ => None,
        }
    }

    /// Harness ID a saved session must carry for the daemon to resume it.
    fn resumable_id(self) -> Option<&'static str> {
        match self {
            Self::Codex => Some("codex"),
            Self::Claude => Some("claude-code"),
            Self::Terminal | Self::Other => None,
        }
    }

    fn detect(direct: Option<Self>, status: Option<&AgentStatus>) -> Self {
        let reported = status
            .and_then(|s| s.labels.get("app"))
            .map_or(Kind::Terminal, |id| Kind::reported(id));
        // A tool reporting its own progress, or an unnamed legacy hook,
        // should not obscure a known direct launch.
        match reported {
            Kind::Codex | Kind::Claude => reported,
            _ => direct.unwrap_or(reported),
        }
    }

    fn visual(self) -> (&'static str, &'static str) {
        match self {
            Self::Terminal => ("Terminal", "icons/terminal.svg"),
            Self::Codex => ("Codex", "icons/codex.svg"),
            Self::Claude => ("Claude Code", "icons/claude.svg"),
            Self::Other => ("AI agent", "icons/agent.svg"),
        }
    }
}

/// Use the same automatic title for the terminal menu's rename prefill.
pub fn rename_title(terminal: &Terminal, shell: &ShellType) -> Option<String> {
    let mut title = terminal.title()?;
    if Kind::detect(Kind::direct(shell), terminal.agent_status().as_ref()) == Kind::Claude {
        strip_claude_marker(&mut title);
    }
    Some(title)
}

/// Strip Claude's activity marker from automatic OSC titles. Custom names bypass this step.
fn strip_claude_marker(title: &mut String) {
    if let Some((prefix, label)) = title.split_once(' ')
        && !label.trim().is_empty()
        && matches!(
            prefix.trim_end_matches('\u{fe0f}'),
            "✳" | "✱" | "◐" | "◑" | "⠁" | "⠂" | "⠄" | "⠈" | "⠐" | "⠠"
        )
    {
        title.drain(..prefix.len() + 1);
    }
}

#[derive(Default)]
struct State<'a> {
    shell: Option<&'a ShellType>,
    checks: &'a [Check],
    status: Option<AgentStatus>,
    osc_title: Option<&'a mut String>,
    bell: bool,
    minimized: bool,
    waiting: bool,
    submitted: bool,
    active: bool,
    hook: bool,
    start_page: bool,
}

#[derive(Clone)]
pub struct TerminalIndicator {
    /// Same result for the palette and icon, even when a bell covers the icon.
    /// None means recovery is unavailable, or there is no saved ID and no
    /// recognized agent with a conversation to lose.
    pub session_linked: Option<bool>,
    path: &'static str,
    color: u32,
    title: String,
    detail: Option<String>,
    identity: &'static str,
    identity_color: u32,
    informative: bool,
}

impl TerminalIndicator {
    /// Pair the indicator with the OSC title to display beside it.
    pub fn for_pane(
        workspace: &Workspace,
        pane: Option<&LayoutNode>,
        terminal: Option<&Terminal>,
        active: bool,
        hook: bool,
        t: &ThemeColors,
    ) -> (Self, Option<String>) {
        let mut title = terminal.and_then(Terminal::title);
        let mut state = State {
            osc_title: title.as_mut(),
            active,
            hook,
            ..Default::default()
        };
        let mut recovery = AgentRecovery::Unavailable;
        if let Some(LayoutNode::Terminal {
            terminal_id,
            shell_type,
            minimized,
            start_page,
            ..
        }) = pane
        {
            state.minimized = *minimized;
            state.start_page = start_page.is_some();
            if let Some(id) = terminal_id {
                state.shell = Some(shell_type);
                (recovery, state.checks) = workspace
                    .recovery_hooks
                    .for_terminal(&workspace.remote_sync, id);
                state.submitted = workspace.remote_sync.submitted_input(id);
            }
        }
        if let Some(terminal) = terminal {
            state.bell = terminal.has_bell() || terminal.has_notification();
            state.status = terminal.agent_status();
            state.waiting = terminal.is_waiting_for_input();
            // Known here at once, before the daemon's next snapshot.
            state.submitted |= terminal.submitted_input();
        }
        (Self::resolve(state, recovery, t), title)
    }

    fn resolve(state: State<'_>, recovery: AgentRecovery<'_>, t: &ThemeColors) -> Self {
        // The wire layout may leave an inherited Windows shell unresolved.
        // WSL uses a different agent home, so keep the generic hint there.
        #[cfg(windows)]
        let checks = match state.shell {
            Some(ShellType::Wsl { .. } | ShellType::Default) => &[][..],
            _ => state.checks,
        };
        #[cfg(not(windows))]
        let checks = state.checks;
        let status = state.status.as_ref();
        let direct = state.shell.and_then(Kind::direct);
        let kind = Kind::detect(direct, status);
        let (name, identity) = kind.visual();
        let name = if state.start_page {
            "Start Page"
        } else if state.hook && kind == Kind::Terminal {
            "Hook terminal"
        } else {
            name
        };
        let mut title = name.to_owned();
        if let Some(status) = status {
            let mut label = status.lifecycle.label().to_owned();
            label[..1].make_ascii_uppercase();
            title.push_str(&format!(" · {label}"));
            if let Some(text) = status
                .custom
                .as_deref()
                .map(display_snippet)
                .filter(|s| !s.is_empty())
            {
                title.push_str(&format!(" · {text}"));
            }
        } else if state.waiting {
            title.push_str(" · Idle");
        }
        let color = if let Some(status) = status {
            status.lifecycle.theme_color(t)
        } else if state.hook {
            t.term_yellow
        } else if state.waiting {
            t.border_idle
        } else if state.active && !state.minimized {
            t.success
        } else {
            t.text_muted
        };
        // A saved session survives an agent's exit. It can describe a past
        // conversation, but cannot by itself identify a running process.
        let harness = kind.resumable_id();
        // Codex reports its session ID with the first prompt, so a fresh agent
        // has nothing to lose yet. In a shell, Enter only proves a command ran.
        let started = status.is_some_and(|s| s.lifecycle != AgentLifecycle::Idle)
            || (direct.is_some() && state.submitted);
        let (session_linked, detail) = match recovery {
            AgentRecovery::Attached(session)
                if is_uuid_like(&session.session_id)
                    && harness.is_none_or(|id| id == session.agent) =>
            {
                (
                    Some(true),
                    Some(format!("Last saved session ID  {}", session.session_id)),
                )
            }
            AgentRecovery::Missing | AgentRecovery::Attached(_) if harness.is_some() && started => {
                let hint = checks
                    .iter()
                    .find(|check| Some(check.agent.id()) == harness)
                    .map(|check| check.status.warning(check.agent))
                    .unwrap_or("No saved session. Check the hook or use /resume.");
                (Some(false), Some(hint.to_owned()))
            }
            _ => (None, None),
        };
        let informative = kind != Kind::Terminal || status.is_some() || detail.is_some();
        let (path, icon_color) = if state.bell {
            ("icons/bell.svg", t.border_bell)
        } else if session_linked == Some(false) {
            ("icons/unlink.svg", t.folder_orange)
        } else if state.minimized {
            ("icons/terminal-minimized.svg", color)
        } else {
            (identity, color)
        };
        if kind == Kind::Claude
            && let Some(title) = state.osc_title
        {
            strip_claude_marker(title);
        }
        Self {
            session_linked,
            path,
            color: icon_color,
            title,
            detail,
            identity,
            identity_color: color,
            informative,
        }
    }

    /// Tooltip text; `None` for a plain terminal, whose tab needs no tooltip.
    pub fn note(&self) -> Option<SharedString> {
        self.informative.then(|| match &self.detail {
            Some(detail) => format!("{}\n{detail}", self.title).into(),
            None => self.title.clone().into(),
        })
    }

    pub fn tooltip(&self, window: &mut Window, cx: &mut App) -> AnyView {
        let this = self.clone();
        Tooltip::element(move |_, _| {
            v_flex()
                .gap(px(4.0))
                .child(
                    h_flex()
                        .gap(px(6.0))
                        .child(
                            svg()
                                .path(this.identity)
                                .size(px(14.0))
                                .text_color(rgb(this.identity_color)),
                        )
                        .child(this.title.clone()),
                )
                .children(this.detail.clone())
        })
        .build(window, cx)
    }

    pub fn icon(self, size: Pixels) -> impl IntoElement {
        div()
            .id("terminal-indicator")
            .flex_shrink_0()
            .size(size)
            .child(svg().path(self.path).size(size).text_color(rgb(self.color)))
            .when(self.informative, |d| {
                d.tooltip(move |window, cx| self.tooltip(window, cx))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{State, TerminalIndicator};
    use okena_core::{
        agent_status::AgentStatus, api::ApiAgentAttachment, shell::ShellType,
        theme::DARK_THEME as THEME,
    };
    use okena_workspace::remote_sync::AgentRecovery::{Attached, Missing, Unavailable};

    const ID: &str = "12345678-9abc-4def-8901-234567890abc";

    #[test]
    fn claude_titles_omit_the_automatic_marker_even_under_a_bell_or_warning() {
        let shell = ShellType::Program {
            path: "claude.exe".into(),
            args: vec![],
        };
        let render = |text: &str, shell, bell, recovery| {
            let mut title = text.to_owned();
            let state = State {
                shell,
                bell,
                osc_title: Some(&mut title),
                submitted: true,
                ..Default::default()
            };
            (TerminalIndicator::resolve(state, recovery, &THEME), title)
        };
        for marker in ["✳", "✳\u{fe0f}", "◐", "◑", "⠂", "⠐"] {
            let title = format!("{marker} Hook v rámci okna");
            let (icon, label) = render(&title, Some(&shell), false, Unavailable);
            assert_eq!(label, "Hook v rámci okna");
            assert_eq!(icon.path, "icons/claude.svg");
            assert_eq!(render(&title, None, false, Unavailable).1, title);
        }
        for (bell, path) in [(true, "icons/bell.svg"), (false, "icons/unlink.svg")] {
            let (icon, label) = render("◐ Topic", Some(&shell), bell, Missing);
            assert_eq!(icon.path, path);
            assert_eq!(label, "Topic");
        }
        for title in ["✳", "✳ ", "✳keep", "Keep ✳ this", "⭐ Other"] {
            assert_eq!(render(title, Some(&shell), false, Unavailable).1, title);
        }
    }

    #[test]
    fn direct_program_and_wire_shell_share_icon_and_only_warn_when_enabled() {
        for shell in [
            ShellType::Program {
                path: "codex".into(),
                args: vec!["--no-daemon".into()],
            },
            ShellType::Custom {
                path: r"C:\Tools\Codex.EXE".into(),
                args: vec![],
            },
        ] {
            let state = || State {
                shell: Some(&shell),
                submitted: true,
                ..Default::default()
            };
            let off = TerminalIndicator::resolve(state(), Unavailable, &THEME);
            assert_eq!(off.session_linked, None);
            assert_eq!(off.path, "icons/codex.svg");
            assert!(off.detail.is_none());
            let missing = TerminalIndicator::resolve(state(), Missing, &THEME);
            assert_eq!(missing.path, "icons/unlink.svg");
            assert_eq!(missing.color, THEME.folder_orange);
            assert_eq!(missing.identity, "icons/codex.svg");
            let mut session = ApiAgentAttachment {
                agent: "codex".into(),
                session_id: ID.into(),
            };
            let linked = TerminalIndicator::resolve(state(), Attached(&session), &THEME);
            assert_eq!(linked.session_linked, Some(true));
            assert_eq!(linked.path, off.path);
            assert!(linked.note().is_some_and(|note| note.contains(ID)));
            session.agent = "claude-code".into();
            let stale = TerminalIndicator::resolve(state(), Attached(&session), &THEME);
            assert_eq!(stale.session_linked, Some(false));
            assert_eq!(stale.path, missing.path);
            assert!(stale.note().is_some_and(|note| !note.contains(ID)));
        }
    }

    fn test_terminal(bytes: &[u8]) -> okena_terminal::terminal::Terminal {
        use okena_terminal::terminal::{Terminal, TerminalSize, TerminalTransport};
        struct Sink;
        impl TerminalTransport for Sink {
            fn send_input(&self, _: &str, _: &[u8]) {}
            fn resize(&self, _: &str, _: u16, _: u16) {}
            fn uses_mouse_backend(&self) -> bool {
                false
            }
        }
        let terminal = Terminal::new(
            "pane".into(),
            TerminalSize::default(),
            std::sync::Arc::new(Sink),
            String::new(),
        );
        terminal.process_output(bytes);
        terminal
    }

    fn terminal_status(bytes: &[u8]) -> AgentStatus {
        test_terminal(bytes).agent_status().expect("parsed status")
    }

    #[test]
    fn rename_uses_the_same_osc_label_without_changing_the_terminal_title() {
        let terminal = test_terminal(b"");
        let claude = ShellType::Program {
            path: "claude".into(),
            args: vec![],
        };
        for frame in ["◐", "◑", "✳"] {
            let raw = format!("{frame} Topic");
            terminal.process_output(format!("\x1b]2;{raw}\x07").as_bytes());
            assert_eq!(
                super::rename_title(&terminal, &claude).as_deref(),
                Some("Topic")
            );
            assert_eq!(
                super::rename_title(&terminal, &ShellType::Default),
                Some(raw)
            );
        }
        terminal.process_output(b"\x1b]7501;state=working:app=claude-code\x07");
        assert_eq!(
            super::rename_title(&terminal, &ShellType::Default).as_deref(),
            Some("Topic")
        );
    }

    #[test]
    fn a_fresh_agent_does_not_warn_before_its_conversation_starts() {
        let shell = ShellType::Program {
            path: "codex".into(),
            args: vec![],
        };
        let path = |shell, status: Option<&[u8]>, submitted| {
            let state = State {
                shell,
                status: status.map(terminal_status),
                submitted,
                ..Default::default()
            };
            let icon = TerminalIndicator::resolve(state, Missing, &THEME);
            let warned = icon.path == "icons/unlink.svg";
            assert_eq!(icon.session_linked, warned.then_some(false));
            icon.path
        };
        let idle: &[u8] = b"\x1b]7501;state=idle:app=codex\x07";
        let working: &[u8] = b"\x1b]7501;state=working:app=codex\x07";

        assert_eq!(path(Some(&shell), None, false), "icons/codex.svg");
        assert_eq!(path(Some(&shell), Some(idle), false), "icons/codex.svg");
        assert_eq!(path(Some(&shell), None, true), "icons/unlink.svg");
        // Inside a shell, the Enter that launched the agent is not a prompt.
        assert_eq!(path(None, Some(idle), true), "icons/codex.svg");
        assert_eq!(path(None, Some(working), false), "icons/unlink.svg");
    }

    #[test]
    fn local_hook_status_only_changes_the_action_on_a_missing_link() {
        use okena_workspace::recovery_hooks::{Agent, Check, Status};
        let shell = ShellType::Program {
            path: "codex.cmd".into(),
            args: vec![],
        };
        for (status, action) in [
            (Status::Missing, "Install the hook"),
            (Status::Installed, "codex resume"),
            (Status::NeedsTrust, "/hooks"),
            (Status::Modified, "approval"),
            (
                Status::OtherInstallation {
                    registered: "private path".into(),
                    current: "current path".into(),
                },
                "Replace",
            ),
            (Status::External, "Check Settings"),
            (Status::Disabled { installed: false }, "Enable"),
            (Status::Error("private path".into()), "Check Settings"),
        ] {
            let checks = [Check {
                agent: Agent::Codex,
                path: Default::default(),
                status,
            }];
            let render = |recovery| {
                TerminalIndicator::resolve(
                    State {
                        shell: Some(&shell),
                        submitted: true,
                        checks: &checks,
                        ..Default::default()
                    },
                    recovery,
                    &THEME,
                )
            };
            let missing = render(Missing);
            assert_eq!(missing.path, "icons/unlink.svg");
            let note = missing.note().unwrap();
            assert!(note.contains(action));
            assert!(!note.contains("private path"));
            assert!(render(Unavailable).detail.is_none());
            let saved = okena_core::api::ApiAgentAttachment {
                agent: "codex".into(),
                session_id: ID.into(),
            };
            assert!(render(Attached(&saved)).detail.unwrap().contains(ID));
        }
    }

    #[cfg(windows)]
    #[test]
    fn wsl_and_unresolved_shells_do_not_recommend_a_windows_hook() {
        use okena_workspace::recovery_hooks::{Agent, Check, Status};
        let checks = [Check {
            agent: Agent::Codex,
            path: Default::default(),
            status: Status::Missing,
        }];
        for shell in [ShellType::Wsl { distro: None }, ShellType::Default] {
            let state = State {
                shell: Some(&shell),
                checks: &checks,
                status: Some(terminal_status(b"\x1b]7501;state=working:app=codex\x07")),
                ..Default::default()
            };
            let warning = TerminalIndicator::resolve(state, Missing, &THEME);
            assert_eq!(warning.path, "icons/unlink.svg");
            assert!(!warning.note().unwrap().contains("Install"));
        }
    }

    #[test]
    fn a_session_the_daemon_cannot_resume_counts_as_missing() {
        // `claude` is a display alias; only `claude-code` has a resume command.
        let mut session = ApiAgentAttachment {
            agent: "claude".into(),
            session_id: ID.into(),
        };
        let state = || State {
            status: Some(terminal_status(b"\x1b]7501;state=working:app=claude\x07")),
            ..Default::default()
        };
        let alias = TerminalIndicator::resolve(state(), Attached(&session), &THEME);
        assert_eq!(alias.path, "icons/unlink.svg");
        let off = TerminalIndicator::resolve(state(), Unavailable, &THEME);
        assert_eq!(off.path, "icons/claude.svg");
        assert!(off.detail.is_none());
        session.agent = "claude-code".into();
        let saved = TerminalIndicator::resolve(state(), Attached(&session), &THEME);
        assert_eq!(saved.path, "icons/claude.svg");
    }

    #[test]
    fn program_status_identifies_codex_inside_a_shell() {
        let state = State {
            status: Some(terminal_status(b"\x1b]7501;state=working:app=codex\x07")),
            ..Default::default()
        };
        let session = ApiAgentAttachment {
            agent: "codex".into(),
            session_id: ID.into(),
        };
        let icon = TerminalIndicator::resolve(state, Attached(&session), &THEME);
        assert_eq!(icon.path, "icons/codex.svg");
        assert!(icon.note().is_some_and(|note| note.contains(ID)));
    }

    #[test]
    fn agent_status_keeps_color_and_bounded_detail_under_warning_and_bell() {
        // OSC 9001 labels: {"agent":"claude-code"}, message: Running\ntests
        let status = terminal_status(b"\x1b]9001;st=working;lbl=eyJhZ2VudCI6ImNsYXVkZS1jb2RlIn0=;msg=UnVubmluZwp0ZXN0cw==\x07");
        let state = |bell| State {
            status: Some(status.clone()),
            bell,
            ..Default::default()
        };
        let icon = TerminalIndicator::resolve(state(false), Missing, &THEME);
        assert_eq!(icon.identity, "icons/claude.svg");
        assert_eq!(icon.title, "Claude Code · Working · Running tests");
        assert_eq!(icon.identity_color, THEME.term_yellow);
        assert_eq!(icon.path, "icons/unlink.svg");
        let bell = TerminalIndicator::resolve(state(true), Missing, &THEME);
        assert_eq!(bell.path, "icons/bell.svg");
        assert_eq!(bell.note(), icon.note());
    }

    #[test]
    fn legacy_status_and_tool_progress_do_not_hide_a_direct_launch() {
        let shell = ShellType::Program {
            path: "claude".into(),
            args: vec![],
        };
        for bytes in [
            b"\x1b]9001;st=working\x07".as_slice(),
            b"\x1b]7501;state=working:app=terraform\x07",
        ] {
            let state = State {
                shell: Some(&shell),
                status: Some(terminal_status(bytes)),
                ..Default::default()
            };
            let icon = TerminalIndicator::resolve(state, Missing, &THEME);
            assert_eq!(icon.identity, "icons/claude.svg");
            assert_eq!(icon.path, "icons/unlink.svg");
        }
        let state = State {
            status: Some(terminal_status(b"\x1b]9001;st=working\x07")),
            ..Default::default()
        };
        assert_eq!(
            TerminalIndicator::resolve(state, Missing, &THEME).path,
            "icons/agent.svg"
        );
    }

    #[test]
    fn unknown_agent_shell_and_minimized_pane_have_distinct_fallbacks() {
        let state = State {
            // OSC 9001 labels: {"agent":"other"}
            status: Some(terminal_status(
                b"\x1b]9001;st=done;lbl=eyJhZ2VudCI6Im90aGVyIn0=\x07",
            )),
            ..Default::default()
        };
        let agent = TerminalIndicator::resolve(state, Missing, &THEME);
        assert_eq!(agent.path, "icons/agent.svg");
        assert!(agent.detail.is_none());
        let ordinary = State {
            status: Some(terminal_status(
                b"\x1b]7501;state=working:app=terraform\x07",
            )),
            ..Default::default()
        };
        assert_eq!(
            TerminalIndicator::resolve(ordinary, Missing, &THEME).path,
            "icons/terminal.svg"
        );
        let shell = ShellType::Custom {
            path: "codex-helper.exe".into(),
            args: vec!["claude".into()],
        };
        let state = |minimized| State {
            shell: Some(&shell),
            minimized,
            ..Default::default()
        };
        let plain = TerminalIndicator::resolve(state(false), Missing, &THEME);
        assert_eq!(plain.path, "icons/terminal.svg");
        assert!(plain.note().is_none());
        assert_eq!(
            TerminalIndicator::resolve(state(true), Missing, &THEME).path,
            "icons/terminal-minimized.svg"
        );
    }
}
