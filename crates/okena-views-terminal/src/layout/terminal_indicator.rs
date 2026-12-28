//! Shared presentation for a pane's tab, sidebar entry and title bars.
use gpui::prelude::*;
use gpui::*;
use gpui_component::{h_flex, tooltip::Tooltip, v_flex};
use okena_core::{
    agent_session::is_uuid_like,
    agent_status::{AgentStatus, display_snippet},
    shell::ShellType,
    theme::ThemeColors,
};
use okena_terminal::terminal::Terminal;
use okena_workspace::{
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
            "codex" | "codex.exe" => Some(Self::Codex),
            "claude" | "claude.exe" => Some(Self::Claude),
            _ => None,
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

#[derive(Default)]
struct State<'a> {
    shell: Option<&'a ShellType>,
    status: Option<AgentStatus>,
    bell: bool,
    minimized: bool,
    waiting: bool,
    active: bool,
    hook: bool,
    start_page: bool,
}

#[derive(Clone)]
pub struct TerminalIndicator {
    path: &'static str,
    color: u32,
    title: String,
    detail: Option<String>,
    identity: &'static str,
    identity_color: u32,
}

impl TerminalIndicator {
    pub fn new(
        workspace: &Workspace,
        pane: Option<&LayoutNode>,
        terminal: Option<&Terminal>,
        active: bool,
        hook: bool,
        t: &ThemeColors,
    ) -> Self {
        let mut state = State {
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
                recovery = workspace.remote_sync.agent_recovery(id);
            }
        }
        if let Some(terminal) = terminal {
            state.bell = terminal.has_bell() || terminal.has_notification();
            state.status = terminal.agent_status();
            state.waiting = terminal.is_waiting_for_input();
        }
        Self::resolve(state, recovery, t)
    }

    fn resolve(state: State<'_>, recovery: AgentRecovery<'_>, t: &ThemeColors) -> Self {
        let status = state.status.as_ref();
        let reported = status
            .and_then(|s| s.labels.get("app"))
            .map_or(Kind::Terminal, |id| Kind::reported(id));
        // A tool reporting its own progress, or an unnamed legacy hook,
        // should not obscure a known direct launch.
        let kind = match reported {
            Kind::Codex | Kind::Claude => reported,
            _ => state.shell.and_then(Kind::direct).unwrap_or(reported),
        };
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
        let supported = matches!(kind, Kind::Codex | Kind::Claude);
        let mut missing = false;
        let detail = match recovery {
            AgentRecovery::Attached(session)
                if is_uuid_like(&session.session_id)
                    && (!supported || Kind::reported(&session.agent) == kind) =>
            {
                let prefix = if !supported {
                    "Last session ID"
                } else {
                    "Session ID"
                };
                Some(format!("{prefix}  {}", session.session_id))
            }
            AgentRecovery::Missing | AgentRecovery::Attached(_) if supported => {
                missing = true;
                Some("No saved session. Check the hook or use /resume.".to_owned())
            }
            _ => None,
        };
        let (path, icon_color) = if state.bell {
            ("icons/bell.svg", t.border_bell)
        } else if missing {
            ("icons/unlink.svg", t.folder_orange)
        } else if state.minimized {
            ("icons/terminal-minimized.svg", color)
        } else {
            (identity, color)
        };
        Self {
            path,
            color: icon_color,
            title,
            detail,
            identity,
            identity_color: color,
        }
    }

    pub fn note(&self) -> SharedString {
        match &self.detail {
            Some(detail) => format!("{}\n{detail}", self.title).into(),
            None => self.title.clone().into(),
        }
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
            .tooltip(move |window, cx| self.tooltip(window, cx))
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
                ..Default::default()
            };
            let off = TerminalIndicator::resolve(state(), Unavailable, &THEME);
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
            assert_eq!(linked.path, off.path);
            assert!(linked.note().contains(ID));
            session.agent = "claude-code".into();
            let stale = TerminalIndicator::resolve(state(), Attached(&session), &THEME);
            assert_eq!(stale.path, missing.path);
            assert!(!stale.note().contains(ID));
        }
    }

    fn terminal_status(bytes: &[u8]) -> AgentStatus {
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
        terminal.agent_status().expect("parsed status")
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
        assert!(icon.note().contains(ID));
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
        assert!(plain.detail.is_none());
        assert_eq!(
            TerminalIndicator::resolve(state(true), Missing, &THEME).path,
            "icons/terminal-minimized.svg"
        );
    }
}
