pub mod actions;
pub mod auth_reload;
mod claude;
pub mod download;
pub mod health;
pub mod pair;
pub mod paste_image;
pub mod refresh;
pub mod restart;
pub mod shutdown;
pub mod state;
pub mod stream;
pub mod tokens;
pub mod update;
pub mod usage;

use crate::auth::AuthStore;
use crate::bridge::BridgeSender;
use crate::pty_broadcaster::PtyBroadcaster;
use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::Response;
use okena_core::api::{ApiGitStatus, ApiToast, ApiWindow};
use okena_core::client_label::{CLIENT_HEADER, client_label};
use okena_core::git_poll::GitPollTrigger;
use okena_core::ws::ClientPresentationRequest;
use rust_embed::RustEmbed;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

// The web client is built into `<repo>/web/dist`. This crate's manifest dir is
// `<repo>/crates/okena-remote-server`, so reach the repo root via `../../`.
// `web/dist` is gitignored; `allow_missing` keeps fresh checkouts building and
// `serve_web_asset` reports the missing client instead.
#[derive(RustEmbed)]
#[folder = "$CARGO_MANIFEST_DIR/../../web/dist"]
#[allow_missing = true]
struct WebAssets;

/// What the caller says it is, for the device list only. `None` when the header
/// is missing or malformed.
fn sent_client_label(headers: &HeaderMap) -> Option<String> {
    headers
        .get(CLIENT_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(client_label)
}

/// Shared state available to all route handlers.
#[derive(Clone)]
pub struct AppState {
    pub bridge_tx: BridgeSender,
    pub claude_hub: Arc<crate::claude_remote::ClaudeRemoteHub>,
    pub auth_store: Arc<AuthStore>,
    pub broadcaster: Arc<PtyBroadcaster>,
    pub state_version: Arc<tokio::sync::watch::Sender<u64>>,
    pub start_time: Instant,
    pub git_status: Arc<tokio::sync::watch::Sender<HashMap<String, ApiGitStatus>>>,
    /// Broadcast of daemon-originated toasts. Each WS connection subscribes a
    /// receiver and forwards [`WsOutbound::Toast`] frames; events sent with no
    /// receivers are simply dropped (fire-and-forget, like git status).
    pub toast_tx: Arc<tokio::sync::broadcast::Sender<ApiToast>>,
    /// Toasts raised while the daemon started, before any client could connect.
    /// The desktop is the client meant to show them, so the first connection
    /// that declares windows ([`WsInbound::SetWindows`]) takes them; web and
    /// mobile (no toast surface) and the TUI never declare windows.
    pub startup_toasts: Arc<Mutex<Vec<ApiToast>>>,
    /// One-shot presentation requests (terminal focus, project visibility,
    /// fullscreen) produced by successful external actions and consumed by
    /// connected desktop clients. Never stored in state snapshots.
    pub presentation_tx: Arc<tokio::sync::broadcast::Sender<ClientPresentationRequest>>,
    /// Per-connection set of subscribed terminal IDs (connection_id → terminal_ids).
    /// Puts the owning projects on the git poller's responsive tier, but only for
    /// connections with no entry in `remote_visible_projects`.
    pub remote_subscribed_terminals: Arc<RwLock<HashMap<u64, HashSet<String>>>>,
    /// Per-connection set of project IDs each client currently renders
    /// (connection_id → project_ids), declared via [`WsInbound::SetVisibleProjects`].
    /// The `gh` PR/CI fan-out unions this with the server's own visible set, and
    /// the git poller trusts it over that connection's subscriptions — see
    /// [`WsInbound::SetVisibleProjects`] for why it can't be derived here.
    pub remote_visible_projects: Arc<RwLock<HashMap<u64, HashSet<String>>>>,
    /// Per-connection window list each desktop declared via
    /// [`WsInbound::SetWindows`]; `GET /v1/state` lists these windows.
    pub remote_windows: Arc<RwLock<HashMap<u64, Vec<ApiWindow>>>>,
    /// Live connections from this host (Unix socket or loopback). Their
    /// `remote_windows` entries are the desktops `POST /v1/update/restart`
    /// relaunches.
    pub local_connections: Arc<RwLock<HashSet<u64>>>,
    /// Relaunch requests for the connections each push names.
    pub app_restart_tx: Arc<tokio::sync::broadcast::Sender<update::AppRestartPush>>,
    /// Optional wake-up path for the host git poller when a WS client starts
    /// viewing terminals.
    pub git_poll_trigger_tx: Option<tokio::sync::mpsc::UnboundedSender<GitPollTrigger>>,
    pub next_connection_id: Arc<AtomicU64>,
    /// Count of currently-live authenticated WS connections. The stream route
    /// increments it on accept and decrements it on close; `/v1/shutdown` uses
    /// it for UI-owned lifecycle handoff. (`remote_subscribed_terminals`
    /// only tracks connections that have subscribed to a terminal, so it can't
    /// stand in for a live-connection registry.)
    pub active_connections: Arc<AtomicU64>,
    /// UI-owned daemons shut down once the last connected client leaves after
    /// any desktop has requested lifecycle handoff. Standalone daemons ignore
    /// desktop quit requests.
    pub ui_owned: bool,
    pub shutdown_when_idle: Arc<AtomicBool>,
    /// Set true once at least one authenticated client has connected. Gates the
    /// idle-exit monitor (see [`shutdown::run_idle_exit_monitor`]) so a freshly
    /// spawned UI-owned daemon isn't reaped before its GUI makes first contact.
    pub had_client: Arc<AtomicBool>,
    /// Graceful process-shutdown trigger for `/v1/shutdown`. The shared daemon
    /// run loop awaits it and tears down the socket, discovery file, and
    /// instance lock through normal drops.
    pub process_shutdown: Arc<tokio::sync::Notify>,
    /// Whether the daemon actually bound a same-user local endpoint. Management
    /// routes can only demand more than loopback where one exists — see
    /// [`management_middleware`].
    pub local_bootstrap: bool,
    pub update_info: okena_ext_updater::UpdateInfo,
    /// Agent usage snapshot + refresh requests, shared with the daemon's
    /// usage poller.
    pub usage: crate::usage::UsageHub,
}

#[derive(Clone, Copy, Debug)]
pub enum PeerInfo {
    Tcp(SocketAddr),
    Local,
}

impl PeerInfo {
    pub fn is_local_trusted(self) -> bool {
        match self {
            Self::Local => true,
            Self::Tcp(addr) => match addr.ip() {
                IpAddr::V4(v4) => v4.is_loopback(),
                // Dual-stack binds can surface an IPv4 loopback peer as the
                // mapped form `::ffff:127.0.0.1`.
                IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                    Some(v4) => v4.is_loopback(),
                    None => v6.is_loopback(),
                },
            },
        }
    }
}

fn request_is_unix_socket(req: &Request) -> bool {
    matches!(req.extensions().get::<PeerInfo>(), Some(PeerInfo::Local))
}

/// Build the complete axum router.
// Each param is a distinct piece of shared router state.
#[allow(clippy::too_many_arguments)]
pub fn build_router(
    bridge_tx: BridgeSender,
    claude_hub: Arc<crate::claude_remote::ClaudeRemoteHub>,
    auth_store: Arc<AuthStore>,
    broadcaster: Arc<PtyBroadcaster>,
    state_version: Arc<tokio::sync::watch::Sender<u64>>,
    start_time: Instant,
    git_status: Arc<tokio::sync::watch::Sender<HashMap<String, ApiGitStatus>>>,
    toast_tx: Arc<tokio::sync::broadcast::Sender<ApiToast>>,
    presentation_tx: Arc<tokio::sync::broadcast::Sender<ClientPresentationRequest>>,
    remote_subscribed_terminals: Arc<RwLock<HashMap<u64, HashSet<String>>>>,
    remote_visible_projects: Arc<RwLock<HashMap<u64, HashSet<String>>>>,
    git_poll_trigger_tx: Option<tokio::sync::mpsc::UnboundedSender<GitPollTrigger>>,
    next_connection_id: Arc<AtomicU64>,
    active_connections: Arc<AtomicU64>,
    process_shutdown: Arc<tokio::sync::Notify>,
    ui_owned: bool,
    had_client: Arc<AtomicBool>,
    local_bootstrap: bool,
    update_info: okena_ext_updater::UpdateInfo,
    usage: crate::usage::UsageHub,
    startup_toasts: Vec<ApiToast>,
) -> Router {
    let state = AppState {
        bridge_tx,
        claude_hub,
        auth_store,
        broadcaster,
        state_version,
        start_time,
        git_status,
        toast_tx,
        startup_toasts: Arc::new(Mutex::new(startup_toasts)),
        presentation_tx,
        remote_subscribed_terminals,
        remote_visible_projects,
        remote_windows: Arc::new(RwLock::new(HashMap::new())),
        local_connections: Arc::new(RwLock::new(HashSet::new())),
        app_restart_tx: Arc::new(tokio::sync::broadcast::channel(4).0),
        git_poll_trigger_tx,
        next_connection_id,
        active_connections,
        process_shutdown,
        ui_owned,
        shutdown_when_idle: Arc::new(AtomicBool::new(false)),
        had_client,
        local_bootstrap,
        update_info,
        usage,
    };

    // Routes that require auth
    let protected = Router::new()
        .route(
            "/v1/state",
            axum::routing::get(state::get_state).layer(gzip()),
        )
        .route(
            "/v1/claude/terminals/{terminal_id}",
            axum::routing::get(claude::get_session).layer(gzip()),
        )
        .route(
            "/v1/claude/sessions/{session_id}",
            axum::routing::get(claude::get_session_by_id),
        )
        .route(
            "/v1/claude/terminals/{terminal_id}/transcript",
            axum::routing::get(claude::get_transcript).layer(gzip()),
        )
        .route(
            "/v1/claude/terminals/{terminal_id}/subagents",
            axum::routing::get(claude::get_subagents),
        )
        .route(
            "/v1/claude/terminals/{terminal_id}/prompt",
            axum::routing::post(claude::post_prompt),
        )
        .route(
            "/v1/claude/terminals/{terminal_id}/dialogs/{dialog_id}",
            axum::routing::post(claude::post_dialog_decision),
        )
        .route(
            "/v1/actions",
            axum::routing::post(actions::post_actions).layer(gzip()),
        )
        .route(
            "/v1/files/download",
            axum::routing::post(download::post_download),
        )
        .route(
            "/v1/files/upload",
            axum::routing::post(paste_image::post_upload_file)
                .layer(DefaultBodyLimit::max(paste_image::FILE_UPLOAD_LIMIT)),
        )
        .route(
            "/v1/terminals/{terminal_id}/paste-image",
            axum::routing::post(paste_image::post_paste_image)
                .layer(DefaultBodyLimit::max(paste_image::IMAGE_UPLOAD_LIMIT)),
        )
        .route(
            "/v1/terminals/{terminal_id}/paste-file",
            axum::routing::post(paste_image::post_paste_file)
                .layer(DefaultBodyLimit::max(paste_image::FILE_UPLOAD_LIMIT)),
        )
        .route("/v1/refresh", axum::routing::post(refresh::post_refresh))
        .route(
            "/v1/usage",
            axum::routing::get(usage::get_usage).layer(gzip()),
        )
        .route(
            "/v1/usage/refresh",
            axum::routing::post(usage::post_refresh),
        )
        .route(
            "/v1/usage/pool/{account_id}",
            axum::routing::get(usage::get_pool_account_history).layer(gzip()),
        )
        .route("/v1/tokens", axum::routing::get(tokens::list_tokens))
        .route(
            "/v1/tokens/{id}",
            axum::routing::delete(tokens::revoke_token),
        )
        .route(
            "/v1/pair-code",
            axum::routing::post(pair::post_pair_code).delete(pair::delete_pair_code),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ));

    // The WebSocket route runs its own handshake auth (query token, first
    // message, or the local socket), so it must stay off the bearer middleware:
    // browsers cannot set an Authorization header on an upgrade request.
    let stream = Router::new().route("/v1/stream", axum::routing::get(stream::ws_handler));

    // Daemon lifecycle and updater routes. Loopback is not an identity — it
    // does not distinguish OS users — so these need the same-user local socket
    // or a bearer token on top of it, wherever such a socket exists.
    // `/v1/auth/reload` is why the local socket is the bootstrap transport: the
    // CLI register flow calls it before the new token is visible in-memory, so
    // requiring a bearer there would deadlock.
    let management = Router::new()
        .route(
            "/v1/auth/reload",
            axum::routing::post(auth_reload::post_reload),
        )
        .route("/v1/restart", axum::routing::post(restart::post_restart))
        .route("/v1/shutdown", axum::routing::post(shutdown::post_shutdown))
        .route(
            "/v1/claude/hook/permission",
            axum::routing::post(claude::post_hook_permission)
                .layer(DefaultBodyLimit::max(claude::HOOK_PERMISSION_BODY_LIMIT)),
        )
        .route(
            "/v1/claude/hook/event",
            axum::routing::post(claude::post_hook_event),
        )
        .route(
            "/v1/claude/channel/poll",
            axum::routing::get(claude::get_channel_poll),
        )
        .route("/v1/update/status", axum::routing::get(update::get_status))
        .route(
            "/v1/update/releases",
            axum::routing::get(update::get_releases),
        )
        .route(
            "/v1/update/release-notes",
            axum::routing::get(update::get_release_notes),
        )
        .route("/v1/update/check", axum::routing::post(update::post_check))
        .route(
            "/v1/update/channel",
            axum::routing::post(update::post_channel),
        )
        .route(
            "/v1/update/revert",
            axum::routing::post(update::post_revert),
        )
        .route(
            "/v1/update/install",
            axum::routing::post(update::post_install),
        )
        .route(
            "/v1/update/dismiss",
            axum::routing::post(update::post_dismiss),
        )
        .route(
            "/v1/update/restart",
            axum::routing::post(update::post_restart),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            management_middleware,
        ));

    // Public routes: liveness, and the pairing handshake that mints the very
    // first token for an off-host client.
    let public = Router::new()
        .route("/health", axum::routing::get(health::get_health))
        .route("/v1/pair", axum::routing::post(pair::post_pair));

    public
        .merge(protected)
        .merge(stream)
        .merge(management)
        .layer(DefaultBodyLimit::max(1024 * 1024)) // 1 MB
        .fallback(serve_web_asset)
        .with_state(state)
}

/// gzip for the JSON routes, applied per route rather than router-wide so file
/// downloads and the WebSocket upgrade keep their raw bodies (and a download
/// keeps its `Content-Length`). A full `/v1/state` runs to hundreds of KB and a
/// remote client refetches it on every `state_changed`; JSON compresses ~7x.
/// Only responses to requests that send `Accept-Encoding: gzip` are compressed.
fn gzip() -> tower_http::compression::CompressionLayer {
    tower_http::compression::CompressionLayer::new()
}

/// Serve embedded web client assets (SPA with index.html fallback for client-side routing).
async fn serve_web_asset(uri: axum::http::Uri) -> axum::response::Response {
    use axum::response::IntoResponse;

    let path = uri.path().trim_start_matches('/');
    let file = if path.is_empty() { "index.html" } else { path };

    match WebAssets::get(file) {
        Some(content) => serve_embedded_file(file, content),
        None => {
            // SPA fallback: serve index.html for unmatched routes
            match WebAssets::get("index.html") {
                Some(content) => serve_embedded_file("index.html", content),
                None => (
                    StatusCode::NOT_FOUND,
                    "web client not built (run: cd web && bun install && bun run build)",
                )
                    .into_response(),
            }
        }
    }
}

fn serve_embedded_file(path: &str, file: rust_embed::EmbeddedFile) -> axum::response::Response {
    use axum::response::IntoResponse;

    let mime = match path.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "application/javascript; charset=utf-8",
        Some("mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    };

    ([(axum::http::header::CONTENT_TYPE, mime)], file.data).into_response()
}

fn bearer_token(req: &Request) -> Option<&str> {
    req.headers()
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|header| header.strip_prefix("Bearer "))
}

/// Whether the caller has proven it may act as this user: it either arrived on
/// the same-user local socket or presented a valid bearer token.
fn caller_is_authorized(state: &AppState, req: &Request) -> bool {
    request_is_unix_socket(req)
        || bearer_token(req).is_some_and(|token| state.auth_store.validate_token(token))
}

/// Auth middleware: validates the Bearer token on protected routes.
/// Unix socket traffic is already same-user scoped by the local transport.
async fn auth_middleware(
    axum::extract::State(state): axum::extract::State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    if !caller_is_authorized(&state, &req) {
        return Err(StatusCode::UNAUTHORIZED);
    }

    Ok(next.run(req).await)
}

/// Management middleware: daemon lifecycle and updater routes stay same-host,
/// and additionally require the local socket or a bearer token — loopback on
/// its own says nothing about which OS user is calling.
async fn management_middleware(
    axum::extract::State(state): axum::extract::State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let local_host = req
        .extensions()
        .get::<PeerInfo>()
        .copied()
        .is_some_and(PeerInfo::is_local_trusted);
    if !local_host {
        return Err(StatusCode::FORBIDDEN);
    }

    // Conditional because the desktop's own quit and update calls have no other
    // way to prove identity where this daemon bound no local endpoint (Windows,
    // or a runtime dir we could not make private); refusing them there would
    // strand unsaved workspace state, so loopback stays the only gate.
    if state.local_bootstrap && !caller_is_authorized(&state, &req) {
        return Err(StatusCode::UNAUTHORIZED);
    }

    Ok(next.run(req).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use tower_service::Service as _;

    #[test]
    fn unix_socket_requests_skip_bearer_auth() {
        let mut req = Request::new(axum::body::Body::empty());
        req.extensions_mut().insert(PeerInfo::Local);

        assert!(request_is_unix_socket(&req));
    }

    #[test]
    fn tcp_loopback_requests_still_require_bearer_auth() {
        let mut req = Request::new(axum::body::Body::empty());
        req.extensions_mut()
            .insert(PeerInfo::Tcp(SocketAddr::from(([127, 0, 0, 1], 19100))));

        assert!(!request_is_unix_socket(&req));
    }

    const LOOPBACK: PeerInfo = PeerInfo::Tcp(SocketAddr::new(
        IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        19100,
    ));
    const OFF_HOST: PeerInfo = PeerInfo::Tcp(SocketAddr::new(
        IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 50)),
        19100,
    ));

    fn test_router(auth_store: Arc<AuthStore>) -> Router {
        router_with_bootstrap(auth_store, true)
    }

    fn router_with_bootstrap(auth_store: Arc<AuthStore>, local_bootstrap: bool) -> Router {
        router_with_usage(
            auth_store,
            local_bootstrap,
            crate::usage::UsageHub::detached(),
        )
    }

    fn router_with_usage(
        auth_store: Arc<AuthStore>,
        local_bootstrap: bool,
        usage: crate::usage::UsageHub,
    ) -> Router {
        router_with(auth_store, local_bootstrap, usage, Vec::new())
    }

    fn router_with(
        auth_store: Arc<AuthStore>,
        local_bootstrap: bool,
        usage: crate::usage::UsageHub,
        startup_toasts: Vec<ApiToast>,
    ) -> Router {
        // Dropping the bridge receiver makes authorized calls fail at the
        // bridge instead of hanging on a reply that never comes.
        let (bridge_tx, _) = crate::bridge::bridge_channel();
        router_with_bridge(
            bridge_tx,
            auth_store,
            local_bootstrap,
            usage,
            startup_toasts,
        )
    }

    fn router_with_bridge(
        bridge_tx: BridgeSender,
        auth_store: Arc<AuthStore>,
        local_bootstrap: bool,
        usage: crate::usage::UsageHub,
        startup_toasts: Vec<ApiToast>,
    ) -> Router {
        let claude_hub = crate::claude_remote::ClaudeRemoteHub::new(
            bridge_tx.clone(),
            Arc::new(tokio::sync::watch::channel(0).0),
        );
        build_router(
            bridge_tx,
            claude_hub,
            auth_store,
            Arc::new(PtyBroadcaster::new()),
            Arc::new(tokio::sync::watch::channel(0).0),
            Instant::now(),
            Arc::new(tokio::sync::watch::channel(HashMap::new()).0),
            Arc::new(tokio::sync::broadcast::channel(8).0),
            Arc::new(tokio::sync::broadcast::channel(8).0),
            Arc::new(RwLock::new(HashMap::new())),
            Arc::new(RwLock::new(HashMap::new())),
            None,
            Arc::new(AtomicU64::new(1)),
            Arc::new(AtomicU64::new(0)),
            Arc::new(tokio::sync::Notify::new()),
            false,
            Arc::new(AtomicBool::new(false)),
            local_bootstrap,
            okena_ext_updater::UpdateInfo::new("0.0.0-test".to_string()),
            usage,
            startup_toasts,
        )
    }

    fn paired_token(store: &AuthStore) -> String {
        let code = store.generate_fresh_code();
        store
            .try_pair(&code, IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), None)
            .expect("pairing succeeds")
    }

    struct Call {
        method: &'static str,
        uri: &'static str,
        peer: PeerInfo,
        upgrade: bool,
        token: Option<String>,
    }

    impl Call {
        fn get(uri: &'static str) -> Self {
            Self {
                method: "GET",
                uri,
                peer: LOOPBACK,
                upgrade: false,
                token: None,
            }
        }

        fn post(uri: &'static str) -> Self {
            Self {
                method: "POST",
                uri,
                peer: LOOPBACK,
                upgrade: false,
                token: None,
            }
        }

        fn via_peer(mut self, peer: PeerInfo) -> Self {
            self.peer = peer;
            self
        }

        fn upgrading(mut self) -> Self {
            self.upgrade = true;
            self
        }

        fn with_token(mut self, token: &str) -> Self {
            self.token = Some(token.to_string());
            self
        }

        async fn status(self, router: &mut Router) -> StatusCode {
            let mut builder = axum::http::Request::builder()
                .method(self.method)
                .uri(self.uri)
                .header("content-type", "application/json");
            if self.upgrade {
                builder = builder
                    .header("upgrade", "websocket")
                    .header("connection", "Upgrade");
            }
            if let Some(token) = &self.token {
                builder = builder.header("authorization", format!("Bearer {token}"));
            }
            let mut req = builder.body(Body::from("{}")).expect("build request");
            req.extensions_mut().insert(self.peer);
            router
                .call(req)
                .await
                .expect("the router is infallible")
                .status()
        }
    }

    #[tokio::test]
    async fn usage_routes_require_auth_and_answer_with_a_snapshot() {
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let token = paired_token(&store);
        let mut router = test_router(store);

        // Off-host callers without a token are refused like every REST route.
        for call in [Call::get("/v1/usage"), Call::post("/v1/usage/refresh")] {
            assert_eq!(
                call.via_peer(OFF_HOST).status(&mut router).await,
                StatusCode::UNAUTHORIZED
            );
        }
        assert_eq!(
            Call::get("/v1/usage")
                .via_peer(OFF_HOST)
                .with_token(&token)
                .status(&mut router)
                .await,
            StatusCode::OK
        );
        // `Call` sends `{}` — refresh everything.
        assert_eq!(
            Call::post("/v1/usage/refresh")
                .via_peer(OFF_HOST)
                .with_token(&token)
                .status(&mut router)
                .await,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn json_routes_are_gzipped_only_when_the_client_accepts_it() {
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let token = paired_token(&store);
        let mut router = test_router(store);
        let encoding = |accept: Option<&'static str>| {
            let mut builder = axum::http::Request::builder()
                .uri("/v1/usage")
                .header("authorization", format!("Bearer {token}"));
            if let Some(accept) = accept {
                builder = builder.header("accept-encoding", accept);
            }
            let mut req = builder.body(Body::empty()).expect("build request");
            req.extensions_mut().insert(OFF_HOST);
            req
        };

        let response = router
            .call(encoding(Some("gzip")))
            .await
            .expect("the router is infallible");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get("content-encoding")
                .map(|v| v.to_str().unwrap()),
            Some("gzip")
        );

        let response = router
            .call(encoding(None))
            .await
            .expect("the router is infallible");
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().get("content-encoding").is_none());
    }

    #[tokio::test]
    async fn pool_account_history_is_served_while_the_pool_lists_it() {
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let token = paired_token(&store);
        let hub = crate::usage::UsageHub::detached();
        let mut router = router_with_usage(store, true, hub.clone());
        let call = || {
            Call::get("/v1/usage/pool/acct-1")
                .via_peer(OFF_HOST)
                .with_token(&token)
        };
        assert_eq!(call().status(&mut router).await, StatusCode::NOT_FOUND);
        assert_eq!(
            Call::get("/v1/usage/pool/acct-1")
                .via_peer(OFF_HOST)
                .status(&mut router)
                .await,
            StatusCode::UNAUTHORIZED
        );

        let pool: okena_core::api::ApiPool = serde_json::from_value(serde_json::json!({
            "today": {
                "left": {"work_seconds": 0.0, "account_week_percent": 0.0},
                "used": {"work_seconds": 0.0, "account_week_percent": 0.0},
                "safe_per_day": {"work_seconds": 0.0, "account_week_percent": 0.0},
                "off_day": {"work_seconds": 0.0, "account_week_percent": 0.0}
            },
            "nonstop": {"type": "blocked"},
            "pace": {"session_fill_seconds": 1.0, "session_week_percent": 1.0, "from_history": false}
        }))
        .unwrap();
        hub.set_pool(Some(pool));
        hub.set_pool_histories(std::collections::HashMap::from([(
            "acct-1".to_string(),
            okena_core::api::ApiPoolAccountHistory {
                account_id: "acct-1".into(),
                windows: Vec::new(),
            },
        )]));
        assert_eq!(call().status(&mut router).await, StatusCode::OK);
    }

    #[tokio::test]
    async fn usage_refresh_validates_the_body_and_forwards_the_provider() {
        use okena_core::api::ApiUsageProvider;
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let token = paired_token(&store);
        let (hub, mut refresh_rx) = crate::usage::UsageHub::new(Default::default());
        // Stand-in poller: ack each request and forward its provider.
        let (seen_tx, mut seen_rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Some(request) = refresh_rx.recv().await {
                let _ = seen_tx.send(request.provider);
                if let Some(applied) = request.applied {
                    let _ = applied.send(Default::default());
                }
            }
        });
        let mut router = router_with_usage(store, true, hub);
        let mut post = async |body: &'static str| {
            let mut req = axum::http::Request::builder()
                .method("POST")
                .uri("/v1/usage/refresh")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(body))
                .expect("build request");
            req.extensions_mut().insert(LOOPBACK);
            router.call(req).await.expect("infallible").status()
        };
        assert_eq!(post(r#"{"provider":"codex"}"#).await, StatusCode::OK);
        assert_eq!(seen_rx.try_recv().unwrap(), Some(ApiUsageProvider::Codex));
        assert_eq!(post("").await, StatusCode::OK);
        assert_eq!(seen_rx.try_recv().unwrap(), None);
        assert_eq!(
            post(r#"{"providr":"codex"}"#).await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            post(r#"{"provider":"gemini"}"#).await,
            StatusCode::BAD_REQUEST
        );
        assert!(seen_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn an_upgrade_header_does_not_bypass_rest_authentication() {
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let mut router = test_router(store);

        assert_eq!(
            Call::get("/v1/state").upgrading().status(&mut router).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            Call::post("/v1/actions")
                .upgrading()
                .status(&mut router)
                .await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            Call::post("/v1/files/download")
                .upgrading()
                .status(&mut router)
                .await,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn rest_routes_still_reject_a_missing_bearer() {
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let mut router = test_router(store);

        assert_eq!(
            Call::get("/v1/state").status(&mut router).await,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn rest_routes_accept_a_valid_bearer() {
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let token = paired_token(&store);
        let mut router = test_router(store);

        assert_ne!(
            Call::get("/v1/state")
                .with_token(&token)
                .status(&mut router)
                .await,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn agent_sessions_in_the_state_reach_only_authorized_same_host_clients() {
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let token = paired_token(&store);
        let (bridge_tx, bridge_rx) = crate::bridge::bridge_channel();
        tokio::spawn(async move {
            while let Ok(message) = bridge_rx.recv().await {
                let state = serde_json::json!({
                    "state_version": 1,
                    "agent_recovery": {"pane": {"agent": "codex", "session_id": "id"}},
                });
                if let Some(reply) = message.reply {
                    let _ = reply.send(crate::bridge::CommandResult::Ok(Some(state)));
                }
            }
        });
        let usage = crate::usage::UsageHub::detached();
        let mut router = router_with_bridge(bridge_tx, store, true, usage, Vec::new());

        for (peer, token, expected) in [
            (OFF_HOST, None, None),
            (LOOPBACK, None, None),
            (OFF_HOST, Some(&token), Some(false)),
            (LOOPBACK, Some(&token), Some(true)),
            (PeerInfo::Local, None, Some(true)),
        ] {
            let mut builder = axum::http::Request::builder().uri("/v1/state");
            if let Some(token) = token {
                builder = builder.header("authorization", format!("Bearer {token}"));
            }
            let mut req = builder.body(Body::empty()).expect("build request");
            req.extensions_mut().insert(peer);
            let response = router.call(req).await.expect("infallible");
            let Some(has_sessions) = expected else {
                assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{peer:?}");
                continue;
            };
            assert_eq!(response.status(), StatusCode::OK, "{peer:?}");
            let body = axum::body::to_bytes(response.into_body(), 1024)
                .await
                .expect("read body");
            let state: serde_json::Value = serde_json::from_slice(&body).expect("json");
            assert_eq!(state["state_version"], 1);
            assert_eq!(
                state.get("agent_recovery").is_some(),
                has_sessions,
                "{peer:?}"
            );
        }
    }

    /// The WebSocket route authenticates inside its own handshake, so the
    /// bearer middleware must not stand in front of it: a plain GET reaches the
    /// upgrade extractor and is rejected there, not by auth or routing.
    #[tokio::test]
    async fn the_stream_route_reaches_its_own_upgrade_handshake() {
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let mut router = test_router(store);

        assert_eq!(
            Call::get("/v1/stream").status(&mut router).await,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn tcp_loopback_alone_cannot_reach_management_routes() {
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let mut router = test_router(store);

        // `/v1/restart` and `/v1/shutdown` are deliberately absent: they are
        // safe here only while the middleware rejects first, and a regression
        // would spawn or stop a real daemon from inside the suite.
        for call in [
            Call::post("/v1/auth/reload"),
            Call::get("/v1/update/status"),
            Call::get("/v1/update/release-notes"),
            Call::post("/v1/update/check"),
            Call::post("/v1/update/channel"),
            Call::post("/v1/update/install"),
            Call::post("/v1/update/dismiss"),
            Call::post("/v1/update/restart"),
        ] {
            let uri = call.uri;
            assert_eq!(
                call.status(&mut router).await,
                StatusCode::UNAUTHORIZED,
                "{uri} must not trust loopback on its own"
            );
        }
    }

    #[tokio::test]
    async fn management_routes_accept_a_bearer_or_the_local_socket() {
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let token = paired_token(&store);
        let mut router = test_router(store);

        assert_eq!(
            Call::get("/v1/update/status")
                .with_token(&token)
                .status(&mut router)
                .await,
            StatusCode::OK
        );
        assert_eq!(
            Call::get("/v1/update/status")
                .via_peer(PeerInfo::Local)
                .status(&mut router)
                .await,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn revert_from_a_different_channel_is_rejected_before_downloading() {
        let mut router = test_router(Arc::new(AuthStore::with_secret(vec![7u8; 32])));
        let mut request = axum::http::Request::post("/v1/update/revert")
            .header("content-type", "application/json")
            .body(Body::from(
                r#"{"version":"nightly-20261121-292fa56","keep_config":true}"#,
            ))
            .unwrap();
        request.extensions_mut().insert(PeerInfo::Local);
        let response = router.call(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn legacy_install_without_a_body_reaches_the_install_guard() {
        let mut router = test_router(Arc::new(AuthStore::with_secret(vec![7u8; 32])));
        let mut request = axum::http::Request::post("/v1/update/install")
            .body(Body::empty())
            .unwrap();
        request.extensions_mut().insert(PeerInfo::Local);
        let response = router.call(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
    }

    /// Restarting into an update needs one installed and waiting; otherwise
    /// the daemon must neither restart nor push anything to the desktops.
    #[tokio::test]
    async fn update_restart_refuses_without_an_installed_update() {
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let token = paired_token(&store);
        let mut router = test_router(store);

        assert_eq!(
            Call::post("/v1/update/restart")
                .with_token(&token)
                .status(&mut router)
                .await,
            StatusCode::CONFLICT
        );
    }

    /// A daemon with no same-user local endpoint (Windows, or a runtime dir it
    /// could not make private) has no bootstrap transport, so management stays
    /// on the pre-existing loopback-only gate rather than locking the desktop
    /// out of its own quit and update calls.
    #[tokio::test]
    async fn management_falls_back_to_loopback_without_a_local_endpoint() {
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let mut router = router_with_bootstrap(store, false);

        assert_eq!(
            Call::get("/v1/update/status").status(&mut router).await,
            StatusCode::OK
        );
        assert_eq!(
            Call::get("/v1/update/status")
                .via_peer(OFF_HOST)
                .status(&mut router)
                .await,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn release_notes_reject_a_missing_or_unparsable_version() {
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let mut router = test_router(store);

        for uri in [
            "/v1/update/release-notes",
            "/v1/update/release-notes?version=garbage",
        ] {
            assert_eq!(
                Call::get(uri)
                    .via_peer(PeerInfo::Local)
                    .status(&mut router)
                    .await,
                StatusCode::BAD_REQUEST,
                "{uri}"
            );
        }
    }

    #[tokio::test]
    async fn management_routes_stay_closed_to_off_host_callers() {
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let token = paired_token(&store);
        let mut router = test_router(store);

        assert_eq!(
            Call::get("/v1/update/status")
                .via_peer(OFF_HOST)
                .with_token(&token)
                .status(&mut router)
                .await,
            StatusCode::FORBIDDEN
        );
    }

    type TestFrame = tokio_tungstenite::tungstenite::Message;
    type TestFrameError = tokio_tungstenite::tungstenite::Error;

    async fn spawn_stream_server(auth_store: Arc<AuthStore>) -> SocketAddr {
        serve_router(test_router(auth_store)).await
    }

    async fn serve_router(router: Router) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind a loopback listener");
        let addr = listener.local_addr().expect("listener address");
        tokio::spawn(async move {
            let _ = crate::serve::serve_plain(listener, router, std::future::pending::<()>()).await;
        });
        addr
    }

    /// The `type` of the next text frame, or `None` if the daemon closed first.
    async fn next_frame_type<S>(socket: &mut S) -> Option<String>
    where
        S: futures::Stream<Item = Result<TestFrame, TestFrameError>> + Unpin,
    {
        use futures::StreamExt as _;

        loop {
            match tokio::time::timeout(std::time::Duration::from_secs(5), socket.next()).await {
                Ok(Some(Ok(TestFrame::Text(text)))) => {
                    let frame: serde_json::Value = serde_json::from_str(&text).ok()?;
                    return frame
                        .get("type")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string);
                }
                Ok(Some(Ok(_))) => continue,
                _ => return None,
            }
        }
    }

    /// Like `next_frame_type`, but skips the periodic pushes
    /// (`system_stats_changed`, `usage_changed`): the stream sends them on its
    /// own timers, starting right after `auth_ok`.
    async fn next_frame_type_skipping_periodic<S>(socket: &mut S) -> Option<String>
    where
        S: futures::Stream<Item = Result<TestFrame, TestFrameError>> + Unpin,
    {
        loop {
            let frame_type = next_frame_type(socket).await;
            if !matches!(
                frame_type.as_deref(),
                Some("system_stats_changed" | "usage_changed")
            ) {
                return frame_type;
            }
        }
    }

    async fn send_frame<S>(socket: &mut S, frame: serde_json::Value)
    where
        S: futures::Sink<TestFrame, Error = TestFrameError> + Unpin,
    {
        use futures::SinkExt as _;

        socket
            .send(TestFrame::Text(frame.to_string()))
            .await
            .expect("the daemon accepts the frame");
    }

    async fn connect_stream(
        addr: SocketAddr,
    ) -> impl futures::Stream<Item = Result<TestFrame, TestFrameError>>
    + futures::Sink<TestFrame, Error = TestFrameError>
    + Unpin {
        let (socket, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/v1/stream"))
            .await
            .expect("the daemon accepts the upgrade");
        socket
    }

    /// `/v1/stream` sits outside the bearer middleware, so its own handshake is
    /// the only thing standing between a dialer and terminal I/O.
    #[tokio::test]
    async fn the_stream_refuses_a_client_that_presents_no_token() {
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let addr = spawn_stream_server(store).await;
        let mut socket = connect_stream(addr).await;

        send_frame(
            &mut socket,
            serde_json::json!({ "type": "subscribe", "terminal_ids": [] }),
        )
        .await;

        assert_eq!(
            next_frame_type(&mut socket).await.as_deref(),
            Some("auth_failed")
        );
    }

    #[tokio::test]
    async fn the_stream_refuses_an_unknown_token() {
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let addr = spawn_stream_server(store).await;
        let mut socket = connect_stream(addr).await;

        send_frame(
            &mut socket,
            serde_json::json!({ "type": "auth", "token": "not-a-real-token" }),
        )
        .await;

        assert_eq!(
            next_frame_type(&mut socket).await.as_deref(),
            Some("auth_failed")
        );
    }

    #[tokio::test]
    async fn the_stream_accepts_a_valid_token() {
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let token = paired_token(&store);
        let addr = spawn_stream_server(store).await;
        let mut socket = connect_stream(addr).await;

        send_frame(
            &mut socket,
            serde_json::json!({ "type": "auth", "token": token }),
        )
        .await;

        assert_eq!(
            next_frame_type(&mut socket).await.as_deref(),
            Some("auth_ok")
        );
        // The current usage snapshot follows right after auth.
        assert_eq!(
            next_frame_type(&mut socket).await.as_deref(),
            Some("usage_changed")
        );
    }

    /// A client that opts out of host metrics gets no more `system_stats_changed`
    /// pushes (they come every 2 s otherwise).
    #[tokio::test]
    async fn a_client_can_opt_out_of_system_stats() {
        use futures::StreamExt as _;

        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let token = paired_token(&store);
        let addr = spawn_stream_server(store).await;
        let mut socket = connect_stream(addr).await;
        send_frame(
            &mut socket,
            serde_json::json!({ "type": "auth", "token": token }),
        )
        .await;
        assert_eq!(
            next_frame_type(&mut socket).await.as_deref(),
            Some("auth_ok")
        );

        send_frame(
            &mut socket,
            serde_json::json!({ "type": "set_system_stats", "enabled": false }),
        )
        .await;
        // Messages are handled in order: once the ping is answered, the
        // opt-out has been applied.
        send_frame(&mut socket, serde_json::json!({ "type": "ping" })).await;
        loop {
            match next_frame_type(&mut socket).await.as_deref() {
                Some("pong") => break,
                Some(_) => continue,
                None => panic!("stream ended before the pong"),
            }
        }

        let quiet = tokio::time::timeout(std::time::Duration::from_millis(2500), async {
            while let Some(Ok(frame)) = socket.next().await {
                if let TestFrame::Text(text) = frame {
                    assert!(
                        !text.contains("system_stats_changed"),
                        "stats pushed after the opt-out: {text}"
                    );
                }
            }
        })
        .await;
        assert!(quiet.is_err(), "the stream must stay open");
    }

    /// Revocation must end the established stream, not merely refuse the next
    /// handshake — the connection already has terminal read/write.
    #[tokio::test]
    async fn the_stream_ends_when_its_token_is_revoked() {
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let token = paired_token(&store);
        let token_id = store
            .list_tokens()
            .first()
            .map(|info| info.id.clone())
            .expect("the paired token is listed");
        let addr = spawn_stream_server(store.clone()).await;
        let mut socket = connect_stream(addr).await;

        send_frame(
            &mut socket,
            serde_json::json!({ "type": "auth", "token": token }),
        )
        .await;
        assert_eq!(
            next_frame_type(&mut socket).await.as_deref(),
            Some("auth_ok")
        );
        assert_eq!(
            next_frame_type(&mut socket).await.as_deref(),
            Some("usage_changed")
        );

        assert_eq!(
            store.revoke_token(&token_id),
            crate::auth::Revocation::Revoked
        );

        assert_eq!(
            next_frame_type_skipping_periodic(&mut socket)
                .await
                .as_deref(),
            Some("auth_failed")
        );
        assert!(
            next_frame_type_skipping_periodic(&mut socket)
                .await
                .is_none(),
            "the daemon must close the revoked stream"
        );
    }

    async fn call_json(
        router: &mut Router,
        method: &str,
        uri: &str,
        token: &str,
    ) -> (StatusCode, serde_json::Value) {
        let mut req = axum::http::Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .expect("build request");
        req.extensions_mut().insert(OFF_HOST);
        let response = router.call(req).await.expect("the router is infallible");
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read the body");
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    async fn stream_with_token(
        addr: SocketAddr,
        token: &str,
    ) -> impl futures::Stream<Item = Result<TestFrame, TestFrameError>>
    + futures::Sink<TestFrame, Error = TestFrameError>
    + Unpin {
        let mut socket = connect_stream(addr).await;
        send_frame(
            &mut socket,
            serde_json::json!({ "type": "auth", "token": token }),
        )
        .await;
        assert_eq!(
            next_frame_type(&mut socket).await.as_deref(),
            Some("auth_ok")
        );
        socket
    }

    /// okena#447: the token from before a refresh used to stay valid, and so did
    /// the connection opened with it.
    #[tokio::test]
    async fn removing_a_refreshed_device_refuses_all_its_tokens_and_ends_its_streams() {
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let other = paired_token(&store);
        let old = paired_token(&store);
        let mut router = test_router(store.clone());
        let addr = spawn_stream_server(store).await;

        let (status, body) = call_json(&mut router, "POST", "/v1/refresh", &old).await;
        assert_eq!(status, StatusCode::OK);
        let new = body["token"].as_str().expect("a new token").to_string();
        let mut old_stream = stream_with_token(addr, &old).await;
        let mut new_stream = stream_with_token(addr, &new).await;
        let mut other_stream = stream_with_token(addr, &other).await;

        // The device's newest row, the one a user would remove.
        let (_, listed) = call_json(&mut router, "GET", "/v1/tokens", &other).await;
        let id = listed["tokens"]
            .as_array()
            .and_then(|rows| rows.last())
            .and_then(|row| row["id"].as_str())
            .expect("the device is listed");
        let uri = format!("/v1/tokens/{id}");
        let (status, _) = call_json(&mut router, "DELETE", &uri, &other).await;
        assert_eq!(status, StatusCode::OK);

        for (name, token) in [("new", &new), ("old", &old)] {
            for (method, uri) in [("GET", "/v1/tokens"), ("POST", "/v1/refresh")] {
                let (status, _) = call_json(&mut router, method, uri, token).await;
                assert_eq!(status, StatusCode::UNAUTHORIZED, "{name} token, {uri}");
            }
        }
        for (name, stream) in [("new", &mut new_stream), ("old", &mut old_stream)] {
            assert_eq!(
                next_frame_type_skipping_periodic(stream).await.as_deref(),
                Some("auth_failed"),
                "{name} stream"
            );
            assert!(
                next_frame_type_skipping_periodic(stream).await.is_none(),
                "the daemon must close the {name} stream"
            );
        }

        send_frame(&mut other_stream, serde_json::json!({ "type": "ping" })).await;
        assert_eq!(
            next_frame_type_skipping_periodic(&mut other_stream)
                .await
                .as_deref(),
            Some("pong"),
            "another device stays connected"
        );
    }

    /// okena#443: over loopback TCP every desktop start, reconnect and refresh
    /// used to show up in Settings, Devices.
    #[tokio::test]
    async fn the_local_desktop_connection_is_never_a_paired_device() {
        use crate::local::{self, DaemonEndpoint, EnsuredDaemon};
        use okena_transport::client::connection::try_refresh_token;
        use okena_transport::client::{ConnectionEvent, TOKEN_REFRESH_AGE_SECS};
        use std::time::Duration;

        let dir = tempfile::tempdir().expect("temp config dir");
        let store = Arc::new(AuthStore::open_in(dir.path()));
        let phone = paired_token(&store);
        let addr = serve_router(router_with_bootstrap(store.clone(), false)).await;
        std::fs::write(
            dir.path().join("remote.json"),
            format!(
                r#"{{"port": {}, "pid": {}}}"#,
                addr.port(),
                std::process::id()
            ),
        )
        .expect("advertise the daemon");

        let ensure = || async {
            let dir = dir.path().to_path_buf();
            tokio::task::spawn_blocking(move || -> EnsuredDaemon {
                local::ensure_local_daemon_in(&dir, Duration::from_secs(5), Duration::ZERO)
                    .expect("attach to the advertised daemon")
            })
            .await
            .expect("the attach does not panic")
        };
        let devices = |token: String| async move {
            let endpoint = DaemonEndpoint {
                host: addr.ip().to_string(),
                port: addr.port(),
                token,
                local_endpoint: None,
            };
            tokio::task::spawn_blocking(move || local::list_paired_devices(&endpoint))
                .await
                .expect("the request does not panic")
                .expect("the token is accepted")
        };

        // Start, then reconnect after the daemon was re-discovered.
        let _ = ensure().await;
        let mut config = ensure().await.connection_config();
        let desktop = config.saved_token.clone().expect("TCP needs a token");
        assert_eq!(devices(desktop.clone()).await.len(), 1);

        // The first ten-minute check finds a fresh token.
        let (event_tx, event_rx) = async_channel::unbounded();
        assert!(!try_refresh_token(&config, "desktop", &event_tx).await);

        // A refresh that is due.
        config.token_obtained_at = config
            .token_obtained_at
            .map(|at| at - TOKEN_REFRESH_AGE_SECS);
        assert!(try_refresh_token(&config, "desktop", &event_tx).await);
        let Ok(ConnectionEvent::TokenRefreshed { token, .. }) = event_rx.try_recv() else {
            panic!("a due refresh reports the new token");
        };
        let listed = devices(token.clone()).await;
        assert_eq!(listed.len(), 1);

        // The one row is the phone, and a daemon restart changes nothing.
        let restarted = AuthStore::open_in(dir.path());
        assert!(restarted.validate_token(&token));
        assert!(restarted.validate_token(&desktop));
        assert_eq!(restarted.list_tokens().len(), 1);
        assert_eq!(
            restarted.revoke_token(&listed[0].id),
            crate::auth::Revocation::Revoked
        );
        assert!(!restarted.validate_token(&phone));
        assert!(restarted.validate_token(&token));
    }

    /// Pair over HTTP with the given client header; the new device's name.
    async fn name_after_pairing(client: Option<&[u8]>) -> Option<String> {
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let mut router = test_router(store.clone());
        let mut builder = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/pair")
            .header("content-type", "application/json");
        if let Some(client) = client {
            builder = builder.header("x-okena-client", client);
        }
        let body = serde_json::json!({ "code": store.generate_fresh_code() }).to_string();
        let mut req = builder.body(Body::from(body)).expect("build request");
        req.extensions_mut().insert(OFF_HOST);
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(SocketAddr::from((
                [192, 168, 1, 50],
                19100,
            ))));

        let response = router.call(req).await.expect("the router is infallible");

        assert_eq!(response.status(), StatusCode::OK);
        let devices = store.list_tokens();
        assert_eq!(devices.len(), 1);
        devices[0].name.clone()
    }

    #[tokio::test]
    async fn pairing_stores_what_the_client_says_it_is() {
        assert_eq!(
            name_after_pairing(Some(b"mobile; Android 15"))
                .await
                .as_deref(),
            Some("Mobile · Android 15")
        );
    }

    #[tokio::test]
    async fn pairing_never_depends_on_the_client_header() {
        assert_eq!(name_after_pairing(None).await, None);
        assert_eq!(name_after_pairing(Some(b"")).await, None);
        assert_eq!(name_after_pairing(Some(b"mobile; \xff\xfe")).await, None);
        let long = format!("mobile; {}", "x".repeat(4000));
        let name = name_after_pairing(Some(long.as_bytes())).await;
        assert!(name.is_some_and(|name| name.chars().count() < 60));
    }

    /// Refresh over HTTP with the given client header; the new token.
    async fn refresh_as(router: &mut Router, token: &str, client: Option<&[u8]>) -> String {
        let mut builder = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/refresh")
            .header("authorization", format!("Bearer {token}"));
        if let Some(client) = client {
            builder = builder.header("x-okena-client", client);
        }
        let mut req = builder.body(Body::empty()).expect("build request");
        req.extensions_mut().insert(OFF_HOST);
        let response = router.call(req).await.expect("the router is infallible");
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read the body");
        let body: serde_json::Value = serde_json::from_slice(&body).expect("a JSON body");
        body["token"].as_str().expect("a new token").to_string()
    }

    /// okena#451: a paired client used to keep the label it paired with.
    #[tokio::test]
    async fn a_refresh_shows_what_the_client_is_now() {
        let dir = tempfile::tempdir().expect("temp config dir");
        let store = Arc::new(AuthStore::open_in(dir.path()));
        let mut router = test_router(store.clone());
        let unnamed = paired_token(&store);
        let paired = store.list_tokens();
        assert_eq!(paired[0].name, None);

        for (client, label) in [
            ("mobile; Android 15", "Mobile · Android 15"),
            ("mobile; Android 16", "Mobile · Android 16"),
        ] {
            refresh_as(&mut router, &unnamed, Some(client.as_bytes())).await;

            // The previous tokens are still valid and older.
            for store in [&store, &Arc::new(AuthStore::open_in(dir.path()))] {
                let listed = store.list_tokens();
                assert_eq!(listed.len(), 1);
                assert_eq!(listed[0].id, paired[0].id);
                assert_eq!(listed[0].name.as_deref(), Some(label));
            }
        }
    }

    #[tokio::test]
    async fn a_refresh_without_valid_details_keeps_the_latest_label() {
        let long = format!("fridge; {}", "x".repeat(4000));
        for client in [
            None,
            Some(&b""[..]),
            Some(b"mobile; \xff\xfe"),
            Some(long.as_bytes()),
        ] {
            let dir = tempfile::tempdir().expect("temp config dir");
            let store = Arc::new(AuthStore::open_in(dir.path()));
            let mut router = test_router(store.clone());
            let code = store.generate_fresh_code();
            let first = store
                .try_pair(
                    &code,
                    IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                    Some("Mobile · Android 15".to_string()),
                )
                .expect("pairing succeeds");
            let latest = refresh_as(&mut router, &first, Some(b"mobile; Android 16")).await;

            // `first` itself still carries the old label.
            for token in [&first, &latest] {
                let refreshed = refresh_as(&mut router, token, client).await;
                assert!(store.validate_token(&refreshed));
                for store in [&store, &Arc::new(AuthStore::open_in(dir.path()))] {
                    let listed = store.list_tokens();
                    assert_eq!(listed.len(), 1);
                    assert_eq!(listed[0].name.as_deref(), Some("Mobile · Android 16"));
                }
            }
        }
    }

    /// The label is the client's own claim: it moves no token between devices
    /// and does not hide or reveal the desktop.
    #[tokio::test]
    async fn a_label_changes_nothing_but_the_text() {
        let dir = tempfile::tempdir().expect("temp config dir");
        let desktop = crate::local::mint_local_token_in(dir.path(), true)
            .expect("mint")
            .token;
        let store = Arc::new(AuthStore::open_in(dir.path()));
        let mut router = test_router(store.clone());
        let phone = paired_token(&store);
        let other = paired_token(&store);
        let expires_at = store.authenticate(&phone).expect("valid").expires_at;

        let refreshed = refresh_as(&mut router, &phone, Some(b"desktop; Same 1")).await;
        refresh_as(&mut router, &other, Some(b"desktop; Same 1")).await;
        store
            .refresh_token(&desktop, true, Some("Desktop · Same 1".to_string()))
            .expect("refresh");

        let listed = store.list_tokens();
        assert_eq!(listed.len(), 2, "one row per pairing, none for the desktop");
        assert_eq!(
            store.authenticate(&phone).expect("valid").expires_at,
            expires_at
        );
        store.revoke_token(&listed[0].id);
        assert!(!store.validate_token(&phone));
        assert!(!store.validate_token(&refreshed));
        assert!(store.validate_token(&other));
        assert!(store.validate_token(&desktop));
    }

    /// A desktop token used from another host must not stay out of sight.
    #[tokio::test]
    async fn an_off_host_refresh_of_a_desktop_token_is_listed() {
        let dir = tempfile::tempdir().expect("temp config dir");
        let desktop = crate::local::mint_local_token_in(dir.path(), true)
            .expect("mint")
            .token;
        let store = Arc::new(AuthStore::open_in(dir.path()));
        let mut router = test_router(store.clone());

        for (peer, listed) in [(LOOPBACK, 0), (OFF_HOST, 1)] {
            assert_eq!(
                Call::post("/v1/refresh")
                    .via_peer(peer)
                    .with_token(&desktop)
                    .status(&mut router)
                    .await,
                StatusCode::OK
            );
            assert_eq!(store.list_tokens().len(), listed, "{peer:?}");
        }

        // It is one device from then on, and removing it spares the desktop.
        let (_, body) = call_json(&mut router, "POST", "/v1/refresh", &desktop).await;
        let off_host = body["token"].as_str().expect("a new token").to_string();
        let before = store.list_tokens().len();
        let (_, body) = call_json(&mut router, "POST", "/v1/refresh", &off_host).await;
        let refreshed = body["token"].as_str().expect("a new token").to_string();
        assert_eq!(store.list_tokens().len(), before);
        let id = store.authenticate(&refreshed).expect("valid").token_id;
        let uri = format!("/v1/tokens/{id}");
        let (status, _) = call_json(&mut router, "DELETE", &uri, &desktop).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!store.validate_token(&off_host));
        assert!(!store.validate_token(&refreshed));
        assert!(store.validate_token(&desktop));
    }

    #[tokio::test]
    async fn the_cli_token_and_its_refresh_are_one_device() {
        let dir = tempfile::tempdir().expect("temp config dir");
        let cli = crate::local::mint_local_token_in(dir.path(), false)
            .expect("mint")
            .token;
        let store = Arc::new(AuthStore::open_in(dir.path()));
        let refreshed = store.refresh_token(&cli, true, None).expect("refresh");
        let listed = store.list_tokens();
        assert_eq!(listed.len(), 1);
        let name = listed[0].name.as_deref();
        assert!(
            name.is_some_and(|name| name.starts_with("CLI · ")),
            "{name:?}"
        );

        store.revoke_token(&listed[0].id);

        assert!(!store.validate_token(&cli));
        assert!(!store.validate_token(&refreshed));
    }

    #[tokio::test]
    async fn an_unsaved_removal_is_reported() {
        let dir = tempfile::tempdir().expect("temp config dir");
        let store = Arc::new(AuthStore::open_in(dir.path()));
        let phone = paired_token(&store);
        let other = paired_token(&store);
        let mut router = test_router(store.clone());
        let uri = format!("/v1/tokens/{}", store.list_tokens()[0].id);
        let blocker = dir.path().join("remote_tokens.json.tmp");
        std::fs::create_dir(&blocker).expect("block the write");

        let (status, _) = call_json(&mut router, "DELETE", &uri, &other).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!store.validate_token(&phone));

        std::fs::remove_dir(&blocker).expect("unblock the write");
        let (status, _) = call_json(&mut router, "DELETE", &uri, &other).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!AuthStore::open_in(dir.path()).validate_token(&phone));
    }

    /// Connect over loopback TCP with a fresh token and read up to `auth_ok`.
    async fn authed_stream(
        addr: SocketAddr,
        store: &AuthStore,
    ) -> impl futures::Stream<Item = Result<TestFrame, TestFrameError>>
    + futures::Sink<TestFrame, Error = TestFrameError>
    + Unpin {
        let token = paired_token(store);
        let mut socket = connect_stream(addr).await;
        send_frame(
            &mut socket,
            serde_json::json!({ "type": "auth", "token": token }),
        )
        .await;
        assert_eq!(
            next_frame_type(&mut socket).await.as_deref(),
            Some("auth_ok")
        );
        socket
    }

    /// Frame types up to the `pong` answering a ping sent now. Frames are
    /// handled in order, so these include every reply to earlier frames.
    async fn frames_until_pong<S>(socket: &mut S) -> Vec<String>
    where
        S: futures::Stream<Item = Result<TestFrame, TestFrameError>>
            + futures::Sink<TestFrame, Error = TestFrameError>
            + Unpin,
    {
        send_frame(socket, serde_json::json!({ "type": "ping" })).await;
        let mut seen = Vec::new();
        loop {
            match next_frame_type_skipping_periodic(socket).await {
                Some(frame_type) if frame_type == "pong" => return seen,
                Some(frame_type) => seen.push(frame_type),
                None => panic!("stream ended before the pong"),
            }
        }
    }

    fn set_windows_frame() -> serde_json::Value {
        serde_json::json!({
            "type": "set_windows",
            "windows": [{ "id": "main", "kind": "main", "active": true }],
        })
    }

    /// The startup notice waits for a desktop: a web or mobile client that
    /// connects first (it never declares windows) does not consume it, the
    /// first desktop gets it, and a second desktop does not get it again.
    #[tokio::test]
    async fn the_startup_toast_skips_clients_without_windows_and_reaches_one_desktop() {
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let startup = ApiToast {
            id: "startup".to_string(),
            level: "warning".to_string(),
            message: "Removed a worktree project".to_string(),
            detail: None,
            ttl_ms: 30_000,
            actions: Vec::new(),
        };
        let addr = serve_router(router_with(
            store.clone(),
            true,
            crate::usage::UsageHub::detached(),
            vec![startup],
        ))
        .await;

        let mut web = authed_stream(addr, &store).await;
        assert!(
            !frames_until_pong(&mut web)
                .await
                .contains(&"toast".to_string()),
            "a client without windows cannot show the notice"
        );
        send_frame(
            &mut web,
            serde_json::json!({ "type": "set_windows", "windows": [] }),
        )
        .await;
        assert!(
            !frames_until_pong(&mut web)
                .await
                .contains(&"toast".to_string()),
            "an empty window list is not a desktop"
        );

        let mut desktop = authed_stream(addr, &store).await;
        send_frame(&mut desktop, set_windows_frame()).await;
        assert_eq!(
            frames_until_pong(&mut desktop)
                .await
                .iter()
                .filter(|frame_type| *frame_type == "toast")
                .count(),
            1,
            "the first desktop gets the notice once"
        );

        let mut second = authed_stream(addr, &store).await;
        send_frame(&mut second, set_windows_frame()).await;
        assert!(
            !frames_until_pong(&mut second)
                .await
                .contains(&"toast".to_string()),
            "the notice goes out once per daemon start"
        );
        assert!(
            !frames_until_pong(&mut web)
                .await
                .contains(&"toast".to_string()),
            "and not to the client without windows either"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_local_socket_peer_streams_without_a_token() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("daemon.sock");
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let router = test_router(store);
        let listener = crate::serve::bind_unix_socket(&path).expect("bind the local socket");
        tokio::spawn(crate::serve::serve_unix_listener(
            path.clone(),
            listener,
            router,
            std::future::pending::<()>(),
        ));

        let stream = tokio::net::UnixStream::connect(&path)
            .await
            .expect("connect to the local socket");
        let (mut socket, _) = tokio_tungstenite::client_async("ws://okena.local/v1/stream", stream)
            .await
            .expect("the daemon accepts the upgrade");

        assert_eq!(
            next_frame_type(&mut socket).await.as_deref(),
            Some("auth_ok")
        );
    }

    #[tokio::test]
    async fn health_and_pairing_stay_public() {
        let store = Arc::new(AuthStore::with_secret(vec![7u8; 32]));
        let mut router = test_router(store);

        assert_eq!(
            Call::get("/health").status(&mut router).await,
            StatusCode::OK
        );
        assert_ne!(
            Call::post("/v1/pair").status(&mut router).await,
            StatusCode::UNAUTHORIZED
        );
    }
}
