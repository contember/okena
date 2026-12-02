use crate::settings::settings_entity;
use crate::theme::theme;
use crate::ui::tokens::{ui_text_md, ui_text_sm};
use crate::views::components::simple_input::SimpleInput;
use crate::workspace::settings::{
    HeaderDensity, HostStatsStyle, RemoteSidebarLayout, StatusBarStyle, WorktreeMarker,
};
use gpui::prelude::*;
use gpui::*;
use okena_transport::client::tls::format_fingerprint;

use super::SettingsPanel;
use super::components::*;

impl SettingsPanel {
    pub(super) fn render_general(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let s = settings_entity(cx).read(cx).settings.clone();

        let section = section_container(&t)
            .child(self.render_toggle(
                "focus-border", "Show Focus Border", s.show_focused_border, true,
                |state, val, cx| state.set_show_focused_border(val, cx), cx,
            ))
            .child(self.render_toggle(
                "color-tinted-bg", "Color Tinted Background", s.color_tinted_background, true,
                |state, val, cx| state.set_color_tinted_background(val, cx), cx,
            ))
            .child(self.render_header_density_row(s.header_density, cx))
            .child(self.render_status_bar_style_row(s.status_bar.style, cx))
            .child(self.render_toggle(
                "status-bar-metrics", "Status Bar CPU/Memory", s.status_bar.show_metrics, true,
                |state, val, cx| state.set_status_bar_show_metrics(val, cx), cx,
            ))
            .child(self.render_toggle(
                "status-bar-graphs", "Status Bar CPU/Memory Graph", s.status_bar.metrics_graph, s.status_bar.show_metrics,
                |state, val, cx| state.set_status_bar_metrics_graph(val, cx), cx,
            ))
            .child(self.render_toggle(
                "detached-by-default", "Detached Overlays by Default", s.detached_overlays_by_default, true,
                |state, val, cx| state.set_detached_overlays_by_default(val, cx), cx,
            ))
            .child(self.render_toggle(
                "cap-unfocused-fps", "Limit Unfocused Windows to 10 FPS", s.cap_unfocused_window_fps, true,
                |state, val, cx| state.set_cap_unfocused_window_fps(val, cx), cx,
            ))
            .child(self.render_toggle(
                "whats-new-after-update", "Show What's New After an Update", s.show_whats_new_after_update, true,
                |state, val, cx| state.set_show_whats_new_after_update(val, cx), cx,
            ))
            .child(Self::render_toggle_with_desc(
                "hide-projects-without-terminals", "Hide Projects Without Terminals",
                "Unpinned projects leave the overview when their last terminal closes. The sidebar still lists them.",
                s.hide_projects_without_terminals, true,
                |state, val, cx| state.set_hide_projects_without_terminals(val, cx), cx,
            ))
            .child(self.render_toggle(
                "status-board", "Status Board", s.status_board.enabled, true,
                |state, val, cx| state.set_status_board_enabled(val, cx), cx,
            ))
            .when(s.status_board.enabled, |d| {
                d.child(self.render_worktree_marker_row(s.sidebar.worktree_marker, cx))
                    .child(self.render_board_columns(cx))
            })
            .child(self.render_toggle(
                "remote-server", "Remote Server", s.remote_server_enabled, true,
                |state, val, cx| state.set_remote_server_enabled(val, cx), cx,
            ))
            .when(s.remote_server_enabled, |d| {
                d.child(
                    settings_input_row(
                        "remote-listen-address",
                        "Listen Address",
                        "IP address to bind the remote server. Binding beyond 127.0.0.1 exposes it UNENCRYPTED on the network (token + terminal I/O in cleartext) — only use on a trusted network or behind an SSH/WireGuard tunnel.",
                        &t,
                        cx,
                        true,
                    )
                    .child(input_box(&t).child(
                        SimpleInput::new(&self.listen_address_input).text_size(ui_text_md(cx)),
                    )),
                )
                .child(self.render_toggle(
                    "remote-tls", "Encrypt with TLS", s.remote_tls_enabled, true,
                    |state, val, cx| state.set_remote_tls_enabled(val, cx), cx,
                ))
                .when(s.remote_tls_enabled, |d| {
                    // Show the server cert fingerprint so the user can verify it
                    // against the value the client pinned during pairing. Read
                    // from disk: the server runs in the daemon process.
                    let fingerprint = crate::remote::tls::read_fingerprint(
                        &crate::workspace::persistence::config_dir(),
                    );
                    d.child(
                        settings_input_row(
                            "remote-tls-fingerprint",
                            "Certificate fingerprint (SHA-256)",
                            "When pairing a new device, verify this matches the fingerprint shown on the client before trusting it.",
                            &t,
                            cx,
                            true,
                        )
                        .child(
                            input_box(&t)
                                .font_family("monospace")
                                .text_size(ui_text_sm(cx))
                                .text_color(rgb(t.text_primary))
                                .child(match fingerprint {
                                    Some(fp) => format_fingerprint(&fp),
                                    None => "(server not running — start it to view)".to_string(),
                                }),
                        ),
                    )
                })
            })
            .child(self.render_number_stepper(
                "min-col-width", "Min Column Width", s.min_column_width,
                "{}px", 50.0, 60.0, false,
                |state, val, cx| state.set_min_column_width(val, cx), cx,
            ))
            .child(self.render_number_stepper(
                "min-tile-width", "Min Grid Tile Width", s.min_tile_width,
                "{}px", 50.0, 60.0, false,
                |state, val, cx| state.set_min_tile_width(val, cx), cx,
            ))
            .child(self.render_number_stepper(
                "min-tile-height", "Min Grid Tile Height", s.min_tile_height,
                "{}px", 50.0, 60.0, false,
                |state, val, cx| state.set_min_tile_height(val, cx), cx,
            ));

        // Every sidebar option in one place. Upstream's (LOCAL / REMOTE, host
        // stats, family guide, worktree bell) and the fork's had ended up
        // interleaved with the appearance options.
        let sidebar = section_container(&t)
            .child(self.render_remote_sidebar_layout_row(s.sidebar.remote_layout, cx))
            .child(self.render_host_stats_row(s.sidebar.host_stats, cx))
            .child(self.render_toggle(
                "sidebar-show-agents", "Show Agents Outside Sessions", s.sidebar.show_agents, true,
                |state, val, cx| state.set_sidebar_show_agents(val, cx), cx,
            ))
            .child(self.render_toggle(
                "sidebar-worktree-guide", "Family Guide", s.sidebar.worktree_guide, true,
                |state, val, cx| state.set_sidebar_worktree_guide(val, cx), cx,
            ))
            .child(self.render_toggle(
                "sidebar-worktree-attention", "Bell on Worktrees Needing Attention",
                s.sidebar.worktree_attention, true,
                |state, val, cx| state.set_sidebar_worktree_attention(val, cx), cx,
            ));

        div()
            .child(section_header("Appearance", &t, cx))
            .child(section)
            .child(section_header("Sidebar", &t, cx))
            .child(sidebar)
            .child(section_header("File Opener", &t, cx))
            .child(
                section_container(&t)
                    .child(
                        settings_input_row(
                            "file-opener-command",
                            "Editor Command",
                            "Command to open file paths (empty = system default)",
                            &t,
                            cx,
                            true,
                        )
                        .child(
                            input_box(&t).child(
                                SimpleInput::new(&self.file_opener_input)
                                    .text_size(ui_text_md(cx)),
                            ),
                        ),
                    )
                    .child(Self::render_toggle_with_desc(
                        "close-viewer-on-open-externally",
                        "Close Viewer After Opening Externally",
                        "Clicking \"Open externally\" in the file viewer also closes the viewer",
                        s.close_file_viewer_on_open_externally,
                        false,
                        |state, val, cx| state.set_close_file_viewer_on_open_externally(val, cx),
                        cx,
                    )),
            )
            .child(section_header("Notifications", &t, cx))
            .child({
                let n = s.notifications.clone();
                section_container(&t)
                    .child(self.render_toggle(
                        "desktop-notifications",
                        "Desktop Notifications",
                        n.enabled,
                        // Border only when the sub-toggles follow below.
                        n.enabled,
                        |state, val, cx| state.set_notifications_enabled(val, cx),
                        cx,
                    ))
                    .when(n.enabled, |d| {
                        d.child(self.render_toggle(
                            "notify-osc",
                            "Terminal Alerts (OSC 9 / 777)",
                            n.osc,
                            true,
                            |state, val, cx| state.set_notifications_osc(val, cx),
                            cx,
                        ))
                        .child(self.render_toggle(
                            "notify-bell",
                            "Terminal Bell",
                            n.bell,
                            false,
                            |state, val, cx| state.set_notifications_bell(val, cx),
                            cx,
                        ))
                    })
            })
            .child(section_header("Clipboard", &t, cx))
            .child(section_container(&t).child(self.render_toggle(
                "clipboard-read",
                "Allow Clipboard Read (OSC 52)",
                s.allow_clipboard_read,
                false,
                |state, val, cx| state.set_allow_clipboard_read(val, cx),
                cx,
            )))
    }

    /// Detailed vs. minimal status bar. Minimal drops the numbers next to the
    /// CPU/MEM graphs and usage bars and the "OK" next to each service name;
    /// the exact figures stay one hover away.
    fn render_status_bar_style_row(
        &self,
        current: StatusBarStyle,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = theme(cx);
        let variants = StatusBarStyle::all_variants();
        let segments: Vec<Segment<'_>> = variants
            .iter()
            .map(|style| Segment {
                id: format!("{:?}", style).into(),
                label: style.display_name(),
                selected: *style == current,
                disabled: false,
                tooltip: None,
            })
            .collect();

        settings_row("status-bar-style".to_string(), "Status Bar", &t, cx, true).child(
            segmented_control("status-bar-style", &segments, &t, cx, move |i, _, cx| {
                let style = variants[i];
                settings_entity(cx).update(cx, |state, cx| {
                    state.set_status_bar_style(style, cx);
                });
            }),
        )
    }

    fn render_remote_sidebar_layout_row(
        &self,
        current: RemoteSidebarLayout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = theme(cx);
        let variants = RemoteSidebarLayout::all_variants();
        let segments: Vec<Segment<'_>> = variants
            .iter()
            .map(|layout| Segment {
                disabled: false,
                tooltip: None,
                id: format!("{:?}", layout).into(),
                label: layout.display_name(),
                selected: *layout == current,
            })
            .collect();

        settings_row(
            "sidebar-remote-layout".to_string(),
            "Sidebar Remote Projects",
            &t,
            cx,
            true,
        )
        .child(segmented_control(
            "sidebar-remote-layout",
            &segments,
            &t,
            cx,
            move |i, _, cx| {
                let layout = variants[i];
                settings_entity(cx).update(cx, |state, cx| {
                    state.set_sidebar_remote_layout(layout, cx);
                });
            },
        ))
    }

    fn render_host_stats_row(
        &self,
        current: HostStatsStyle,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = theme(cx);
        let variants = HostStatsStyle::all_variants();
        let segments: Vec<Segment<'_>> = variants
            .iter()
            .map(|style| Segment {
                disabled: false,
                tooltip: None,
                id: format!("{:?}", style).into(),
                label: style.display_name(),
                selected: *style == current,
            })
            .collect();

        settings_row(
            "sidebar-host-stats".to_string(),
            "Sidebar Host CPU/Memory",
            &t,
            cx,
            true,
        )
        .child(segmented_control(
            "sidebar-host-stats",
            &segments,
            &t,
            cx,
            move |i, _, cx| {
                let style = variants[i];
                settings_entity(cx).update(cx, |state, cx| {
                    state.set_sidebar_host_stats(style, cx);
                });
            },
        ))
    }

    fn render_worktree_marker_row(
        &self,
        current: WorktreeMarker,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = theme(cx);
        let variants = WorktreeMarker::all_variants();
        let segments: Vec<Segment<'_>> = variants
            .iter()
            .map(|marker| Segment {
                disabled: false,
                tooltip: None,
                id: format!("{:?}", marker).into(),
                label: marker.display_name(),
                selected: *marker == current,
            })
            .collect();

        settings_row(
            "sidebar-worktree-marker".to_string(),
            "Sidebar Worktree Marker",
            &t,
            cx,
            true,
        )
        .child(segmented_control(
            "sidebar-worktree-marker",
            &segments,
            &t,
            cx,
            move |i, _, cx| {
                let marker = variants[i];
                settings_entity(cx).update(cx, |state, cx| {
                    state.set_sidebar_worktree_marker(marker, cx);
                });
            },
        ))
    }

    fn render_header_density_row(
        &self,
        current: HeaderDensity,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = theme(cx);
        let variants = HeaderDensity::all_variants();
        let segments: Vec<Segment<'_>> = variants
            .iter()
            .map(|density| Segment {
                id: format!("{:?}", density).into(),
                label: density.display_name(),
                selected: *density == current,
                disabled: false,
                tooltip: None,
            })
            .collect();

        settings_row(
            "header-density".to_string(),
            "Project Header Density",
            &t,
            cx,
            true,
        )
        .child(segmented_control(
            "header-density",
            &segments,
            &t,
            cx,
            move |i, _, cx| {
                let density = variants[i];
                settings_entity(cx).update(cx, |state, cx| {
                    state.set_header_density(density, cx);
                });
            },
        ))
    }
}
