use crate::api::{
    ApiAppRestartRequest, ApiFullscreenRequest, ApiGitStatus, ApiOverviewStatusLanesRequest,
    ApiProjectLayoutRequest, ApiProjectPlacementRequest, ApiProjectVisibilityRequest,
    ApiStatusLanesRequest, ApiSystemStats, ApiTerminalFocusRequest, ApiToast, ApiUsage, ApiWindow,
};
use crate::keys::SpecialKey;
use serde::{Deserialize, Serialize};

/// Inbound WebSocket messages (from client)
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum WsInbound {
    Auth {
        token: String,
    },
    Subscribe {
        terminal_ids: Vec<String>,
    },
    Unsubscribe {
        terminal_ids: Vec<String>,
    },
    /// Projects this client currently renders, as a complete replacement set.
    ///
    /// Visibility is client-owned presentation state, so the server cannot
    /// derive it: the desktop keeps its own hidden set in `window-layout.json`,
    /// with its own window ids. Without this the `gh` PR/CI fan-out scopes
    /// itself to the server's own stale copy and silently never refreshes a
    /// project the user is actually looking at. Subscriptions are no substitute
    /// — clients subscribe to every terminal, not just the ones they render.
    SetVisibleProjects {
        project_ids: Vec<String>,
    },
    /// This client's windows, as a complete replacement list (unprefixed
    /// project ids). Windows are client-owned, so `GET /v1/state` can only
    /// list a desktop's windows — and the CLI can only resolve `--window` to
    /// one — once the desktop declares them.
    SetWindows {
        windows: Vec<ApiWindow>,
    },
    /// Whether this connection wants the periodic `system_stats_changed`
    /// push (on by default). A client that never shows host metrics turns it
    /// off; on a phone the 2 s cadence adds up to megabytes a day.
    SetSystemStats {
        enabled: bool,
    },
    SendText {
        terminal_id: String,
        text: String,
    },
    SendBytes {
        terminal_id: String,
        data: Vec<u8>,
    },
    SendSpecialKey {
        terminal_id: String,
        key: SpecialKey,
    },
    Resize {
        terminal_id: String,
        cols: u16,
        rows: u16,
    },
    Ping,
}

/// Outbound WebSocket JSON messages (to client)
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsOutbound {
    AuthOk,
    AuthFailed {
        error: String,
    },
    Subscribed {
        mappings: std::collections::HashMap<String, u32>,
        /// Terminal sizes (cols, rows) keyed by terminal_id.
        /// Clients should pre-resize grids to these dimensions before snapshots arrive.
        #[serde(default)]
        sizes: std::collections::HashMap<String, (u16, u16)>,
    },
    StateChanged {
        state_version: u64,
    },
    Dropped {
        count: u64,
    },
    Pong,
    Error {
        error: String,
    },
    GitStatusChanged {
        projects: std::collections::HashMap<String, ApiGitStatus>,
    },
    SystemStatsChanged {
        stats: ApiSystemStats,
    },
    /// Agent usage (Claude Code / Codex rate limits) measured on the daemon's
    /// machine. Sent once right after `auth_ok` and again whenever the
    /// daemon's usage state changes (fetch started/finished, settings
    /// toggled). Always the full snapshot, never a delta. Older clients
    /// ignore the unknown type.
    UsageChanged {
        usage: ApiUsage,
    },
    /// A daemon-originated toast to display on the client. Fire-and-forget event
    /// (mirrors `GitStatusChanged`): the daemon has no surface of its own, so
    /// notifications it produces (e.g. hook failures) are pushed here and the
    /// client's `ToastManager` renders them.
    Toast(ApiToast),
    /// One-shot request for a connected desktop client to focus and raise an
    /// exact terminal after an external API action succeeds.
    TerminalFocusRequested(ApiTerminalFocusRequest),
    /// One-shot request for a connected desktop client to show or hide a
    /// project in one of its windows after an external API action succeeds.
    ProjectVisibilityRequested(ApiProjectVisibilityRequest),
    /// One-shot request for a connected desktop client to enter or exit
    /// fullscreen in one of its windows after an external API action succeeds.
    FullscreenRequested(ApiFullscreenRequest),
    /// One-shot request for a connected desktop client to show a newly created
    /// project in one of its windows only.
    ProjectPlacementRequested(ApiProjectPlacementRequest),
    /// One-shot request for a connected desktop client to switch one of its
    /// windows to a project layout mode after an external API action succeeds.
    ProjectLayoutRequested(ApiProjectLayoutRequest),
    /// One-shot request for a connected desktop client to show or flatten a
    /// project family's status lanes in one of its windows after an external
    /// API action succeeds.
    StatusLanesRequested(ApiStatusLanesRequest),
    /// One-shot request for a connected desktop client to show or flatten the
    /// status lanes of one of its windows' overview after an external API
    /// action succeeds.
    OverviewStatusLanesRequested(ApiOverviewStatusLanesRequest),
    /// One-shot request for a desktop on the daemon's host to relaunch into an
    /// installed update; sent only to the desktops `POST /v1/update/restart`
    /// names in its reply.
    AppRestartRequested(ApiAppRestartRequest),
    TerminalResized {
        terminal_id: String,
        cols: u16,
        rows: u16,
        /// True when the origin's local user currently holds resize authority.
        /// Clients receiving `true` must stop re-asserting their own window
        /// size so the origin's reclaim sticks. Defaults to `false` for
        /// backward compatibility with servers that don't send the field.
        #[serde(default)]
        server_owns: bool,
    },
}

/// A one-shot presentation request the server pushes to every connected
/// client after an external action succeeds. Desktop windows own this state, so
/// it is never part of a state snapshot and never replays on reconnect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientPresentationRequest {
    FocusTerminal(ApiTerminalFocusRequest),
    ProjectVisibility(ApiProjectVisibilityRequest),
    Fullscreen(ApiFullscreenRequest),
    ProjectPlacement(ApiProjectPlacementRequest),
    ProjectLayout(ApiProjectLayoutRequest),
    StatusLanes(ApiStatusLanesRequest),
    OverviewStatusLanes(ApiOverviewStatusLanesRequest),
}

impl From<ClientPresentationRequest> for WsOutbound {
    fn from(request: ClientPresentationRequest) -> Self {
        match request {
            ClientPresentationRequest::FocusTerminal(request) => {
                WsOutbound::TerminalFocusRequested(request)
            }
            ClientPresentationRequest::ProjectVisibility(request) => {
                WsOutbound::ProjectVisibilityRequested(request)
            }
            ClientPresentationRequest::Fullscreen(request) => {
                WsOutbound::FullscreenRequested(request)
            }
            ClientPresentationRequest::ProjectPlacement(request) => {
                WsOutbound::ProjectPlacementRequested(request)
            }
            ClientPresentationRequest::ProjectLayout(request) => {
                WsOutbound::ProjectLayoutRequested(request)
            }
            ClientPresentationRequest::StatusLanes(request) => {
                WsOutbound::StatusLanesRequested(request)
            }
            ClientPresentationRequest::OverviewStatusLanes(request) => {
                WsOutbound::OverviewStatusLanesRequested(request)
            }
        }
    }
}

// ── Binary frame protocol ──────────────────────────────────────────────────

pub const PROTO_VERSION: u8 = 1;
pub const FRAME_TYPE_PTY: u8 = 1; // server → client: live PTY output
pub const FRAME_TYPE_SNAPSHOT: u8 = 2; // server → client: full screen redraw
pub const FRAME_TYPE_INPUT: u8 = 3; // client → server: terminal input

/// Parse a generic binary frame.
/// Format: [proto_version=1][frame_type][stream_id:u32 BE][payload...]
/// Returns (frame_type, stream_id, payload) or None if invalid.
pub fn parse_binary_frame(data: &[u8]) -> Option<(u8, u32, &[u8])> {
    if data.len() < 6 || data[0] != PROTO_VERSION {
        return None;
    }
    let frame_type = data[1];
    let stream_id = u32::from_be_bytes([data[2], data[3], data[4], data[5]]);
    Some((frame_type, stream_id, &data[6..]))
}

/// Build a generic binary frame.
pub fn build_binary_frame(frame_type: u8, stream_id: u32, data: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(6 + data.len());
    frame.push(PROTO_VERSION);
    frame.push(frame_type);
    frame.extend_from_slice(&stream_id.to_be_bytes());
    frame.extend_from_slice(data);
    frame
}

/// Parse a binary PTY output frame (frame_type must be 1).
/// Format: [proto_version=1][frame_type=1][stream_id:u32 BE][pty_data...]
pub fn parse_pty_frame(data: &[u8]) -> Option<(u32, &[u8])> {
    let (frame_type, stream_id, payload) = parse_binary_frame(data)?;
    if frame_type != FRAME_TYPE_PTY {
        return None;
    }
    Some((stream_id, payload))
}

/// Build a binary PTY output frame.
pub fn build_pty_frame(stream_id: u32, data: &[u8]) -> Vec<u8> {
    build_binary_frame(FRAME_TYPE_PTY, stream_id, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ws_inbound_round_trip() {
        let messages = vec![
            WsInbound::Auth {
                token: "tok123".into(),
            },
            WsInbound::Subscribe {
                terminal_ids: vec!["t1".into(), "t2".into()],
            },
            WsInbound::Unsubscribe {
                terminal_ids: vec!["t1".into()],
            },
            WsInbound::SetVisibleProjects {
                project_ids: vec!["p1".into(), "p2".into()],
            },
            WsInbound::SendText {
                terminal_id: "t1".into(),
                text: "hello".into(),
            },
            WsInbound::SendBytes {
                terminal_id: "t1".into(),
                data: vec![0x1b, 0xff],
            },
            WsInbound::SendSpecialKey {
                terminal_id: "t1".into(),
                key: SpecialKey::Enter,
            },
            WsInbound::Resize {
                terminal_id: "t1".into(),
                cols: 80,
                rows: 24,
            },
            WsInbound::Ping,
        ];
        for msg in messages {
            let json = serde_json::to_string(&msg).unwrap();
            let _parsed: WsInbound = serde_json::from_str(&json).unwrap();
        }
    }

    #[test]
    fn ws_outbound_round_trip() {
        let messages = vec![
            WsOutbound::AuthOk,
            WsOutbound::AuthFailed {
                error: "bad token".into(),
            },
            WsOutbound::Subscribed {
                mappings: [("t1".into(), 1)].into_iter().collect(),
                sizes: [("t1".into(), (120, 40))].into_iter().collect(),
            },
            WsOutbound::StateChanged { state_version: 5 },
            WsOutbound::Dropped { count: 3 },
            WsOutbound::Pong,
            WsOutbound::Error {
                error: "oops".into(),
            },
            WsOutbound::GitStatusChanged {
                projects: [(
                    "p1".into(),
                    ApiGitStatus {
                        branch: Some("main".into()),
                        lines_added: 10,
                        lines_removed: 3,
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
            },
            WsOutbound::SystemStatsChanged {
                stats: ApiSystemStats {
                    cpu_usage: 42.5,
                    memory_used_bytes: 4_294_967_296,
                    memory_total_bytes: 17_179_869_184,
                    memory: None,
                },
            },
            WsOutbound::Toast(ApiToast {
                id: "toast-1".into(),
                level: "error".into(),
                message: "Hook `pre_merge` failed".into(),
                detail: Some("exit code 1".into()),
                ttl_ms: 5000,
                actions: Vec::new(),
            }),
            WsOutbound::TerminalFocusRequested(ApiTerminalFocusRequest {
                project_id: "p1".into(),
                terminal_id: "t1".into(),
                window: Some("main".into()),
            }),
            WsOutbound::ProjectVisibilityRequested(ApiProjectVisibilityRequest {
                project_id: "p1".into(),
                show: false,
                window: None,
            }),
            WsOutbound::FullscreenRequested(ApiFullscreenRequest {
                project_id: "p1".into(),
                terminal_id: None,
                window: Some("main".into()),
            }),
            WsOutbound::TerminalResized {
                terminal_id: "t1".into(),
                cols: 120,
                rows: 40,
                server_owns: true,
            },
        ];
        for msg in messages {
            let json = serde_json::to_string(&msg).unwrap();
            let _parsed: WsOutbound = serde_json::from_str(&json).unwrap();
        }
    }

    /// Desktops read the restart push by its `type` tag and deserialize the
    /// payload from the same flat object, like the presentation requests.
    #[test]
    fn app_restart_request_is_a_tagged_flat_payload() {
        let request = crate::api::ApiAppRestartRequest {
            version: "0.30.0".into(),
            daemon_pid: 4242,
        };
        let value = serde_json::to_value(WsOutbound::AppRestartRequested(request.clone())).unwrap();
        assert_eq!(value["type"], "app_restart_requested");
        assert_eq!(
            serde_json::from_value::<crate::api::ApiAppRestartRequest>(value).unwrap(),
            request
        );
    }

    /// Clients read presentation requests by their `type` tag and deserialize
    /// the payload struct from the same flat object.
    #[test]
    fn presentation_requests_are_tagged_flat_payloads() {
        let visibility = ApiProjectVisibilityRequest {
            project_id: "p1".into(),
            show: false,
            window: Some("main".into()),
        };
        let fullscreen = ApiFullscreenRequest {
            project_id: "p1".into(),
            terminal_id: Some("t1".into()),
            window: None,
        };

        let value = serde_json::to_value(WsOutbound::from(
            ClientPresentationRequest::ProjectVisibility(visibility.clone()),
        ))
        .unwrap();
        assert_eq!(value["type"], "project_visibility_requested");
        assert_eq!(
            serde_json::from_value::<ApiProjectVisibilityRequest>(value).unwrap(),
            visibility
        );

        let value = serde_json::to_value(WsOutbound::from(ClientPresentationRequest::Fullscreen(
            fullscreen.clone(),
        )))
        .unwrap();
        assert_eq!(value["type"], "fullscreen_requested");
        assert_eq!(
            serde_json::from_value::<ApiFullscreenRequest>(value).unwrap(),
            fullscreen
        );

        let placement = ApiProjectPlacementRequest {
            project_id: "p1".into(),
            window: "main".into(),
        };
        let value = serde_json::to_value(WsOutbound::from(
            ClientPresentationRequest::ProjectPlacement(placement.clone()),
        ))
        .unwrap();
        assert_eq!(value["type"], "project_placement_requested");
        assert_eq!(
            serde_json::from_value::<ApiProjectPlacementRequest>(value).unwrap(),
            placement
        );

        let layout = ApiProjectLayoutRequest {
            mode: crate::types::ProjectLayoutMode::Grid,
            window: Some("main".into()),
        };
        let value = serde_json::to_value(WsOutbound::from(
            ClientPresentationRequest::ProjectLayout(layout.clone()),
        ))
        .unwrap();
        assert_eq!(value["type"], "project_layout_requested");
        assert_eq!(value["mode"], "grid");
        assert_eq!(
            serde_json::from_value::<ApiProjectLayoutRequest>(value).unwrap(),
            layout
        );

        let lanes = ApiStatusLanesRequest {
            project_id: "p1".into(),
            on: true,
            window: None,
        };
        let value = serde_json::to_value(WsOutbound::from(ClientPresentationRequest::StatusLanes(
            lanes.clone(),
        )))
        .unwrap();
        assert_eq!(value["type"], "status_lanes_requested");
        assert_eq!(value["project_id"], "p1");
        assert_eq!(value["on"], true);
        assert!(value.get("window").is_none());
        assert_eq!(
            serde_json::from_value::<ApiStatusLanesRequest>(value).unwrap(),
            lanes
        );

        let overview = ApiOverviewStatusLanesRequest {
            on: false,
            window: Some("main".into()),
        };
        let value = serde_json::to_value(WsOutbound::from(
            ClientPresentationRequest::OverviewStatusLanes(overview.clone()),
        ))
        .unwrap();
        assert_eq!(value["type"], "overview_status_lanes_requested");
        assert_eq!(value["on"], false);
        assert_eq!(value["window"], "main");
        assert_eq!(
            serde_json::from_value::<ApiOverviewStatusLanesRequest>(value).unwrap(),
            overview
        );
    }

    #[test]
    fn terminal_resized_server_owns_defaults_false() {
        // Older servers omit `server_owns`; it must deserialize to false so the
        // client keeps its prior behavior (never deferring to the origin).
        let json = r#"{"type":"terminal_resized","terminal_id":"t1","cols":80,"rows":24}"#;
        let parsed: WsOutbound = serde_json::from_str(json).unwrap();
        match parsed {
            WsOutbound::TerminalResized {
                server_owns,
                cols,
                rows,
                ..
            } => {
                assert!(!server_owns);
                assert_eq!((cols, rows), (80, 24));
            }
            _ => panic!("expected TerminalResized"),
        }
    }

    // ── Generic binary frame tests ─────────────────────────────────────

    #[test]
    fn binary_frame_round_trip_all_types() {
        for frame_type in [FRAME_TYPE_PTY, FRAME_TYPE_SNAPSHOT, FRAME_TYPE_INPUT] {
            let data = b"hello world";
            let frame = build_binary_frame(frame_type, 42, data);
            let (ft, sid, payload) = parse_binary_frame(&frame).unwrap();
            assert_eq!(ft, frame_type);
            assert_eq!(sid, 42);
            assert_eq!(payload, data);
        }
    }

    #[test]
    fn binary_frame_empty_payload() {
        let frame = build_binary_frame(FRAME_TYPE_PTY, 1, b"");
        let (ft, sid, payload) = parse_binary_frame(&frame).unwrap();
        assert_eq!(ft, FRAME_TYPE_PTY);
        assert_eq!(sid, 1);
        assert!(payload.is_empty());
    }

    #[test]
    fn binary_frame_too_short() {
        assert!(parse_binary_frame(&[1, 1, 0, 0, 0]).is_none());
        assert!(parse_binary_frame(&[]).is_none());
    }

    #[test]
    fn binary_frame_wrong_proto() {
        let mut frame = build_binary_frame(FRAME_TYPE_PTY, 1, b"x");
        frame[0] = 2; // wrong proto version
        assert!(parse_binary_frame(&frame).is_none());
    }

    #[test]
    fn binary_frame_various_stream_ids() {
        for stream_id in [0, 1, 255, 65535, u32::MAX] {
            let payload = format!("data for {}", stream_id);
            let frame = build_binary_frame(FRAME_TYPE_SNAPSHOT, stream_id, payload.as_bytes());
            let (ft, parsed_id, parsed_data) = parse_binary_frame(&frame).unwrap();
            assert_eq!(ft, FRAME_TYPE_SNAPSHOT);
            assert_eq!(parsed_id, stream_id);
            assert_eq!(parsed_data, payload.as_bytes());
        }
    }

    // ── PTY frame wrapper tests ────────────────────────────────────────

    #[test]
    fn parse_pty_frame_valid() {
        let data = build_pty_frame(42, b"hello");
        let (stream_id, payload) = parse_pty_frame(&data).unwrap();
        assert_eq!(stream_id, 42);
        assert_eq!(payload, b"hello");
    }

    #[test]
    fn parse_pty_frame_too_short() {
        assert!(parse_pty_frame(&[1, 1, 0, 0, 0]).is_none());
        assert!(parse_pty_frame(&[]).is_none());
    }

    #[test]
    fn parse_pty_frame_wrong_proto() {
        let mut data = build_pty_frame(1, b"x");
        data[0] = 2; // wrong proto version
        assert!(parse_pty_frame(&data).is_none());
    }

    #[test]
    fn parse_pty_frame_rejects_snapshot_type() {
        let data = build_binary_frame(FRAME_TYPE_SNAPSHOT, 1, b"x");
        assert!(parse_pty_frame(&data).is_none());
    }

    #[test]
    fn parse_pty_frame_rejects_input_type() {
        let data = build_binary_frame(FRAME_TYPE_INPUT, 1, b"x");
        assert!(parse_pty_frame(&data).is_none());
    }

    #[test]
    fn build_then_parse_pty_frame() {
        for stream_id in [0, 1, 255, 65535, u32::MAX] {
            let payload = format!("data for {}", stream_id);
            let frame = build_pty_frame(stream_id, payload.as_bytes());
            let (parsed_id, parsed_data) = parse_pty_frame(&frame).unwrap();
            assert_eq!(parsed_id, stream_id);
            assert_eq!(parsed_data, payload.as_bytes());
        }
    }
}
