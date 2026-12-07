use crate::auth::AuthStore;
use crate::bridge::BridgeSender;
use crate::pty_broadcaster::PtyBroadcaster;
use crate::routes;
use okena_core::api::{ApiGitStatus, ApiToast};
use okena_core::git_poll::GitPollTrigger;
use okena_core::ws::ClientPresentationRequest;
use okena_transport::client::LocalEndpoint;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, RwLock};
use tokio::sync::watch;

fn tls_listener_allows_plaintext(addr: IpAddr) -> bool {
    addr.is_loopback()
}

/// How often the server retries a remote address it could not listen on.
const UNBOUND_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10);

/// Long enough to be seen on a client that is still starting.
const UNBOUND_TOAST_TTL: std::time::Duration = std::time::Duration::from_secs(30);

/// Handle to a running remote control server.
/// Dropping this will trigger shutdown.
pub struct RemoteServer {
    shutdown_tx: watch::Sender<bool>,
    runtime: Option<tokio::runtime::Runtime>,
    port: u16,
    /// SHA-256 fingerprint (lowercase hex) of the TLS cert, when TLS is enabled.
    cert_fingerprint: Option<String>,
}

impl RemoteServer {
    /// Start the remote control server on a background tokio runtime.
    ///
    /// Tries ports 19100-19200, falling back to OS-assigned (port 0).
    /// Writes `remote.json` with port + pid on success.
    // Each param is a distinct channel/state dependency wired into the server.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        bridge_tx: BridgeSender,
        claude_hub: Arc<crate::claude_remote::ClaudeRemoteHub>,
        auth_store: Arc<AuthStore>,
        broadcaster: Arc<PtyBroadcaster>,
        state_version: Arc<watch::Sender<u64>>,
        bind_addrs: Vec<IpAddr>,
        git_status: Arc<watch::Sender<HashMap<String, ApiGitStatus>>>,
        toast_tx: Arc<tokio::sync::broadcast::Sender<ApiToast>>,
        presentation_tx: Arc<tokio::sync::broadcast::Sender<ClientPresentationRequest>>,
        remote_subscribed_terminals: Arc<RwLock<HashMap<u64, HashSet<String>>>>,
        remote_visible_projects: Arc<RwLock<HashMap<u64, HashSet<String>>>>,
        git_poll_trigger_tx: Option<tokio::sync::mpsc::UnboundedSender<GitPollTrigger>>,
        next_connection_id: Arc<AtomicU64>,
        active_connections: Arc<AtomicU64>,
        process_shutdown: Arc<tokio::sync::Notify>,
        ui_owned: bool,
        tls_enabled: bool,
        app_version: &'static str,
        usage: crate::usage::UsageHub,
        mut startup_toasts: Vec<ApiToast>,
    ) -> anyhow::Result<Self> {
        let _slow = okena_core::timing::SlowGuard::new("RemoteServer::start");
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("okena-remote")
            .build()?;

        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        // Clean up stale remote.json from a previous crash
        cleanup_stale_remote_json();

        let bind_addrs = normalize_bind_addrs(bind_addrs);
        let BoundListeners {
            port,
            listeners,
            unbound,
        } = runtime.block_on(bind_listeners(&bind_addrs))?;
        startup_toasts.extend(unbound_toast(&unbound));
        for (addr, error) in &unbound {
            log::warn!(
                "Remote control server could not listen on {addr}:{port}: {error}. \
                 Local clients are unaffected; retrying every {}s.",
                UNBOUND_RETRY_INTERVAL.as_secs()
            );
        }

        // Load (or generate) the persisted self-signed cert when TLS is enabled.
        // If cert setup fails we deliberately do NOT silently fall back to plain
        // http — that would defeat the point — so the error propagates and the
        // server stays off until the user fixes it.
        let tls_material = if tls_enabled {
            let dir = okena_workspace::persistence::config_dir();
            Some(crate::tls::load_or_generate(&dir)?)
        } else {
            None
        };
        let cert_fingerprint = tls_material.as_ref().map(|m| m.fingerprint.clone());
        let tls_server_config = match tls_material.as_ref() {
            Some(material) => Some(crate::tls::server_config(material)?),
            None => None,
        };

        let scheme = if tls_enabled && bind_addrs.iter().any(|addr| !addr.is_loopback()) {
            "https (remote), http+https (loopback)"
        } else if tls_enabled {
            "http+https (loopback)"
        } else {
            "http/ws"
        };
        log::info!(
            "Remote control server listening on {}:{} ({})",
            listeners
                .iter()
                .map(|(addr, _)| addr.to_string())
                .collect::<Vec<_>>()
                .join(","),
            port,
            scheme
        );
        if let Some(fp) = &cert_fingerprint {
            log::info!(
                "Remote TLS certificate fingerprint (verify this on the client when pairing):\n  {}",
                fp
            );
        }

        // Warn loudly when bound to a non-loopback address WITHOUT TLS: the
        // pairing token and all terminal I/O would travel the network in cleartext.
        if bind_addrs.iter().any(|addr| !addr.is_loopback()) && !tls_enabled {
            log::warn!(
                "Remote control server is bound to a NON-LOOPBACK address ({}:{}) WITHOUT TLS.\n\
                 The connection is UNENCRYPTED (http/ws): the pairing token and all terminal\n\
                 I/O (including passwords, SSH keys, and any typed secrets) are sent in cleartext\n\
                 and visible to anyone on the network. Enable TLS in settings, only use this on a\n\
                 trusted network, or tunnel it over SSH/WireGuard.",
                bind_addrs
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(","),
                port
            );
        }

        let local_endpoint = crate::local::default_local_endpoint();
        #[cfg(unix)]
        let mut local_endpoint = local_endpoint;
        #[cfg(unix)]
        let local_listener = match &local_endpoint {
            Some(LocalEndpoint::UnixSocket { path }) => {
                let path_buf = std::path::PathBuf::from(path);
                // `UnixListener::bind` registers with the tokio reactor, so it
                // must run inside the runtime context. The TCP binds get this for
                // free via `block_on` above; here we're on the plain caller thread
                // (daemon main / GPUI thread), so enter the runtime explicitly.
                let bound = {
                    let _guard = runtime.enter();
                    crate::serve::bind_unix_socket(&path_buf)
                };
                match bound {
                    Ok(listener) => Some((path_buf, listener)),
                    Err(e) => {
                        log::warn!(
                            "Failed to bind local daemon socket at {path}: {e}. \
                             Without it there is no same-user local transport, so the daemon \
                             lifecycle and updater routes fall back to loopback-only access."
                        );
                        local_endpoint = None;
                        None
                    }
                }
            }
            _ => None,
        };

        // Write remote.json
        if let Err(e) = write_remote_json(
            port,
            tls_enabled,
            ui_owned,
            &bind_addrs,
            local_endpoint.as_ref(),
        ) {
            log::warn!("Failed to write remote.json: {}", e);
        }

        // Management routes can only demand more than loopback where the daemon
        // actually has a same-user local endpoint to bootstrap over.
        let local_bootstrap = local_endpoint.is_some();

        let start_time = std::time::Instant::now();
        okena_ext_updater::installer::cleanup_old_binary();
        let update_info = okena_ext_updater::UpdateInfo::for_daemon(app_version.to_string());

        // Set true once a client authenticates; gates the idle-exit monitor so a
        // freshly-spawned daemon isn't reaped before its GUI first connects.
        let had_client = Arc::new(std::sync::atomic::AtomicBool::new(false));

        // Spawn the server task
        let mut shutdown_rx_clone = shutdown_rx.clone();
        runtime.spawn(async move {
            if okena_ext_updater::detect_local_checkout().is_none() {
                routes::update::spawn_background_checker(update_info.clone());
            }

            // UI-owned daemons self-terminate once idle (see
            // `run_idle_exit_monitor`) so a closed or crashed GUI never leaves a
            // daemon holding the instance lock. Spawned here, inside the runtime,
            // BEFORE `build_router` moves the shared handles.
            if ui_owned {
                tokio::spawn(routes::shutdown::run_idle_exit_monitor(
                    active_connections.clone(),
                    had_client.clone(),
                    process_shutdown.clone(),
                ));
            }

            let app = routes::build_router(
                bridge_tx,
                claude_hub,
                auth_store,
                broadcaster,
                state_version,
                start_time,
                git_status,
                toast_tx.clone(),
                presentation_tx,
                remote_subscribed_terminals,
                remote_visible_projects,
                git_poll_trigger_tx,
                next_connection_id,
                active_connections,
                process_shutdown,
                ui_owned,
                had_client,
                local_bootstrap,
                update_info,
                usage,
                startup_toasts,
            );
            #[cfg(unix)]
            let local_server = if let Some((path, listener)) = local_listener {
                Some(tokio::spawn(crate::serve::serve_unix_listener(
                    path,
                    listener,
                    app.clone(),
                    shutdown_signal(shutdown_rx.clone()),
                )))
            } else {
                None
            };

            let mut tcp_servers: Vec<_> = listeners
                .into_iter()
                .map(|(addr, listener)| {
                    spawn_tcp_server(
                        addr,
                        listener,
                        app.clone(),
                        tls_server_config.clone(),
                        shutdown_rx_clone.clone(),
                    )
                })
                .collect();
            if !unbound.is_empty() {
                tcp_servers.push(tokio::spawn(retry_unbound(
                    unbound,
                    port,
                    app.clone(),
                    tls_server_config.clone(),
                    toast_tx,
                    shutdown_rx_clone.clone(),
                )));
            }
            let _ = shutdown_rx_clone.changed().await;
            for handle in tcp_servers {
                let _ = handle.await;
            }

            #[cfg(unix)]
            if let Some(handle) = local_server {
                handle.abort();
            }
        });

        Ok(Self {
            shutdown_tx,
            runtime: Some(runtime),
            port,
            cert_fingerprint,
        })
    }

    /// Get the port the server is listening on.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// SHA-256 fingerprint (lowercase hex) of the TLS cert, when TLS is enabled.
    pub fn cert_fingerprint(&self) -> Option<String> {
        self.cert_fingerprint.clone()
    }

    /// Stop the server gracefully.
    pub fn stop(&mut self) {
        // Signal shutdown
        let _ = self.shutdown_tx.send(true);

        // Shut down the tokio runtime
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(std::time::Duration::from_secs(5));
        }

        // Remove remote.json
        remove_remote_json();

        log::info!("Remote control server stopped");
    }
}

/// Loopback and unspecified addresses always exist, and same-host clients reach
/// the daemon through them; any other address is remote access only.
fn is_local_bind_addr(addr: IpAddr) -> bool {
    addr.is_loopback() || addr.is_unspecified()
}

/// Dedupe, and make sure the server has a local address that must bind: a
/// remote address alone may be missing (e.g. Tailscale is down).
fn normalize_bind_addrs(addrs: Vec<IpAddr>) -> Vec<IpAddr> {
    let mut out = Vec::new();
    for addr in addrs {
        if out.contains(&addr) {
            continue;
        }
        out.push(addr);
    }
    if !out.iter().copied().any(is_local_bind_addr) {
        out.insert(0, IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
    }
    out
}

/// The notice for remote addresses the server could not listen on at startup
/// (e.g. a Tailscale address while Tailscale is down), or `None` when all bound.
fn unbound_toast(unbound: &[(IpAddr, std::io::Error)]) -> Option<ApiToast> {
    let ((_, first_error), _) = unbound.split_first()?;
    let addrs = unbound
        .iter()
        .map(|(addr, _)| addr.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    Some(
        okena_state::Toast::warning(format!("Remote access is not available on {addrs}"))
            .with_detail(format!(
                "{first_error}. Okena works locally and keeps retrying."
            ))
            .with_ttl(UNBOUND_TOAST_TTL)
            .to_api(),
    )
}

struct BoundListeners {
    port: u16,
    listeners: Vec<(IpAddr, tokio::net::TcpListener)>,
    /// Remote addresses that could not be bound on `port`, with the error.
    unbound: Vec<(IpAddr, std::io::Error)>,
}

/// Bind every address on one port, preferring 19100-19200. Local addresses must
/// bind or the call fails; a remote address that cannot bind (missing on this
/// machine) is returned in `unbound` instead of failing the server.
async fn bind_listeners(bind_addrs: &[IpAddr]) -> std::io::Result<BoundListeners> {
    let (local, remote): (Vec<IpAddr>, Vec<IpAddr>) = bind_addrs
        .iter()
        .copied()
        .partition(|addr| is_local_bind_addr(*addr));

    for port in 19100..=19200 {
        let Ok(listeners) = bind_all_on_port(&local, port).await else {
            continue;
        };
        let bound = bind_remote_on_port(listeners, &remote, port).await;
        // A port taken on a remote address moves the whole server to the next
        // port; only an address that cannot bind at all is left unbound.
        if !bound
            .unbound
            .iter()
            .any(|(_, e)| e.kind() == std::io::ErrorKind::AddrInUse)
        {
            return Ok(bound);
        }
    }

    let (primary, rest) = local
        .split_first()
        .expect("normalize_bind_addrs keeps a local address");
    let first = tokio::net::TcpListener::bind(SocketAddr::new(*primary, 0)).await?;
    let port = first.local_addr()?.port();
    let mut listeners = vec![(*primary, first)];
    listeners.extend(bind_all_on_port(rest, port).await?);
    Ok(bind_remote_on_port(listeners, &remote, port).await)
}

/// Add the remote listeners on `port`; the ones that fail go to `unbound`.
async fn bind_remote_on_port(
    mut listeners: Vec<(IpAddr, tokio::net::TcpListener)>,
    remote: &[IpAddr],
    port: u16,
) -> BoundListeners {
    let mut unbound = Vec::new();
    for addr in remote {
        match tokio::net::TcpListener::bind(SocketAddr::new(*addr, port)).await {
            Ok(listener) => listeners.push((*addr, listener)),
            Err(e) => unbound.push((*addr, e)),
        }
    }
    BoundListeners {
        port,
        listeners,
        unbound,
    }
}

async fn bind_all_on_port(
    bind_addrs: &[IpAddr],
    port: u16,
) -> std::io::Result<Vec<(IpAddr, tokio::net::TcpListener)>> {
    let mut listeners = Vec::with_capacity(bind_addrs.len());
    for addr in bind_addrs {
        let listener = tokio::net::TcpListener::bind(SocketAddr::new(*addr, port)).await?;
        listeners.push((*addr, listener));
    }
    Ok(listeners)
}

/// An address still waiting to bind, with the kind of its last error.
struct PendingAddr {
    addr: IpAddr,
    last_error: std::io::ErrorKind,
}

/// Try each still-unbound address once on `port`; return the ones that bound
/// and leave the rest in `pending`. A new kind of error is logged as a warning
/// (e.g. the address appeared but the port is taken on it), a repeat at debug.
async fn bind_unbound(
    pending: &mut Vec<PendingAddr>,
    port: u16,
) -> Vec<(IpAddr, tokio::net::TcpListener)> {
    let mut bound = Vec::new();
    let mut still_pending = Vec::new();
    for PendingAddr { addr, last_error } in pending.drain(..) {
        match tokio::net::TcpListener::bind(SocketAddr::new(addr, port)).await {
            Ok(listener) => bound.push((addr, listener)),
            Err(e) => {
                if e.kind() == last_error {
                    log::debug!("Remote control server still cannot listen on {addr}:{port}: {e}");
                } else {
                    log::warn!("Remote control server still cannot listen on {addr}:{port}: {e}");
                }
                still_pending.push(PendingAddr {
                    addr,
                    last_error: e.kind(),
                });
            }
        }
    }
    *pending = still_pending;
    bound
}

/// Retry the remote addresses that failed at startup until each binds or the
/// server shuts down, then wait for the servers it started.
async fn retry_unbound(
    unbound: Vec<(IpAddr, std::io::Error)>,
    port: u16,
    app: axum::Router,
    tls_config: Option<Arc<rustls::ServerConfig>>,
    toast_tx: Arc<tokio::sync::broadcast::Sender<ApiToast>>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut pending: Vec<PendingAddr> = unbound
        .into_iter()
        .map(|(addr, error)| PendingAddr {
            addr,
            last_error: error.kind(),
        })
        .collect();
    let mut servers = Vec::new();
    let mut interval = tokio::time::interval(UNBOUND_RETRY_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    interval.tick().await;
    while !pending.is_empty() {
        tokio::select! {
            _ = interval.tick() => {}
            _ = shutdown_signal(shutdown_rx.clone()) => break,
        }
        for (addr, listener) in bind_unbound(&mut pending, port).await {
            log::info!("Remote control server now listening on {addr}:{port}");
            // No receiver (no client connected) just drops it.
            let _ = toast_tx.send(
                okena_state::Toast::info(format!("Remote access is available on {addr}")).to_api(),
            );
            servers.push(spawn_tcp_server(
                addr,
                listener,
                app.clone(),
                tls_config.clone(),
                shutdown_rx.clone(),
            ));
        }
    }
    let _ = shutdown_rx.wait_for(|stop| *stop).await;
    for handle in servers {
        let _ = handle.await;
    }
}

fn spawn_tcp_server(
    addr: IpAddr,
    listener: tokio::net::TcpListener,
    app: axum::Router,
    tls_config: Option<Arc<rustls::ServerConfig>>,
    shutdown_rx: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let result = if let Some(tls_config) = tls_config {
            if tls_listener_allows_plaintext(addr) {
                // Preserve local plain-http compatibility only where traffic
                // cannot leave the host.
                crate::serve::serve_dual_stack(
                    listener,
                    app,
                    tls_config,
                    shutdown_signal(shutdown_rx),
                )
                .await
            } else {
                crate::serve::serve_tls(listener, app, tls_config, shutdown_signal(shutdown_rx))
                    .await
            }
        } else {
            // TLS disabled → plain http only.
            crate::serve::serve_plain(listener, app, shutdown_signal(shutdown_rx)).await
        };
        match result {
            Ok(()) => log::info!("Remote control server on {addr} shut down"),
            Err(e) => log::error!("Remote control server on {addr} exited with error: {e}"),
        }
    })
}

impl Drop for RemoteServer {
    fn drop(&mut self) {
        if self.runtime.is_some() {
            self.stop();
        }
    }
}

/// Wait until the shutdown signal is received.
async fn shutdown_signal(mut rx: watch::Receiver<bool>) {
    while !*rx.borrow_and_update() {
        if rx.changed().await.is_err() {
            break;
        }
    }
}

/// Path to remote.json in the config dir.
fn remote_json_path() -> std::path::PathBuf {
    okena_workspace::persistence::config_dir().join("remote.json")
}

/// Write remote.json atomically (temp file + rename).
fn write_remote_json(
    port: u16,
    tls_enabled: bool,
    ui_owned: bool,
    bind_addrs: &[IpAddr],
    local_endpoint: Option<&LocalEndpoint>,
) -> anyhow::Result<()> {
    let path = remote_json_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let mut content = serde_json::json!({
        "port": port,
        "local_host": local_tcp_host(bind_addrs),
        "pid": std::process::id(),
        "tls": tls_enabled,
        "ui_owned": ui_owned,
    });
    if let Some(local_endpoint) = local_endpoint {
        content["local_endpoint"] = serde_json::to_value(local_endpoint)?;
    }

    let tmp_path = path.with_extension("tmp");
    std::fs::write(&tmp_path, serde_json::to_string_pretty(&content)?)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o600);
        std::fs::set_permissions(&tmp_path, perms)?;
    }

    std::fs::rename(&tmp_path, &path)?;

    Ok(())
}

fn local_tcp_host(bind_addrs: &[IpAddr]) -> &'static str {
    if bind_addrs.iter().any(|addr| match addr {
        IpAddr::V4(v4) => *v4 == std::net::Ipv4Addr::LOCALHOST || v4.is_unspecified(),
        IpAddr::V6(_) => false,
    }) {
        return crate::local::LOCAL_HOST;
    }

    if bind_addrs.iter().any(|addr| match addr {
        IpAddr::V4(_) => false,
        IpAddr::V6(v6) => *v6 == std::net::Ipv6Addr::LOCALHOST || v6.is_unspecified(),
    }) {
        return "::1";
    }

    crate::local::LOCAL_HOST
}

/// Read remote.json and return its path + parsed contents ONLY when it still
/// advertises THIS process. The shared pid-guard ensures a late or concurrent
/// teardown never clobbers a successor daemon's discovery file.
fn read_remote_json_if_ours() -> Option<(std::path::PathBuf, serde_json::Value)> {
    let path = remote_json_path();
    let data = std::fs::read_to_string(&path).ok()?;
    let json: serde_json::Value = serde_json::from_str(&data).ok()?;
    let owned_by_us = json
        .get("pid")
        .and_then(|p| p.as_u64())
        .is_some_and(|pid| pid == u64::from(std::process::id()));
    owned_by_us.then_some((path, json))
}

/// Remove remote.json on shutdown, pid-guarded (see `read_remote_json_if_ours`).
pub(crate) fn remove_remote_json() {
    if let Some((path, _)) = read_remote_json_if_ours() {
        let _ = std::fs::remove_file(&path);
    }
}

/// Clean up stale remote.json left behind by a crashed process.
fn cleanup_stale_remote_json() {
    let path = remote_json_path();
    let data = match std::fs::read_to_string(&path) {
        Ok(data) => data,
        Err(_) => return,
    };

    let json: serde_json::Value = match serde_json::from_str(&data) {
        Ok(v) => v,
        Err(_) => {
            let _ = std::fs::remove_file(&path);
            return;
        }
    };

    if let Some(pid) = json.get("pid").and_then(|v| v.as_u64())
        && !crate::local::is_process_alive(pid as u32)
    {
        log::info!("Removing stale remote.json (pid {} is dead)", pid);
        let _ = std::fs::remove_file(&path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_tcp_host_prefers_ipv4_loopback_when_available() {
        let addrs = [
            IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED),
            IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        ];
        assert_eq!(local_tcp_host(&addrs), crate::local::LOCAL_HOST);
    }

    #[test]
    fn local_tcp_host_uses_ipv6_loopback_for_ipv6_only_binds() {
        let addrs = [IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED)];
        assert_eq!(local_tcp_host(&addrs), "::1");
    }

    /// TEST-NET-1 (RFC 5737): never assigned to a host, like a Tailscale
    /// address while Tailscale is down. Only for tests that do not bind it.
    const MISSING_ADDR: &str = "192.0.2.1";

    /// An address this host cannot bind, found by trying. Documentation ranges
    /// bind under `ip_nonlocal_bind=1`; a link-local address without a scope id
    /// never does on Linux.
    fn unbindable_addr() -> IpAddr {
        ["192.0.2.1", "198.51.100.1", "2001:db8::1", "fe80::1"]
            .into_iter()
            .map(|addr| addr.parse::<IpAddr>().unwrap())
            .find(|addr| std::net::TcpListener::bind((*addr, 0)).is_err())
            .expect("this host binds every candidate address")
    }

    /// A listener on a loopback port. On Linux a bound, non-listening
    /// `SO_REUSEADDR` socket also holds the port, so no other process can take
    /// it between dropping the listener and the test rebinding it.
    async fn occupied_loopback_port() -> (
        SocketAddr,
        tokio::net::TcpListener,
        Option<tokio::net::TcpSocket>,
    ) {
        #[cfg(target_os = "linux")]
        {
            let hold = tokio::net::TcpSocket::new_v4().unwrap();
            hold.set_reuseaddr(true).unwrap();
            hold.bind("127.0.0.1:0".parse().unwrap()).unwrap();
            let addr = hold.local_addr().unwrap();
            let occupant = tokio::net::TcpSocket::new_v4().unwrap();
            occupant.set_reuseaddr(true).unwrap();
            occupant.bind(addr).unwrap();
            (addr, occupant.listen(1024).unwrap(), Some(hold))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let occupant = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            (occupant.local_addr().unwrap(), occupant, None)
        }
    }

    #[tokio::test]
    async fn missing_remote_address_does_not_stop_the_local_listener() {
        let missing = unbindable_addr();
        let addrs = normalize_bind_addrs(vec![IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), missing]);

        let bound = bind_listeners(&addrs).await.expect("local bind succeeds");

        let bound_addrs: Vec<IpAddr> = bound.listeners.iter().map(|(addr, _)| *addr).collect();
        assert_eq!(bound_addrs, vec![IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)]);
        assert_eq!(bound.unbound.len(), 1);
        assert_eq!(bound.unbound[0].0, missing);
        tokio::net::TcpStream::connect(("127.0.0.1", bound.port))
            .await
            .expect("local clients still connect");
    }

    #[test]
    fn all_addresses_bound_raises_no_notice() {
        assert!(unbound_toast(&[]).is_none());
    }

    #[test]
    fn unbound_address_is_named_with_its_error() {
        let missing: IpAddr = MISSING_ADDR.parse().unwrap();
        let error = std::io::Error::from(std::io::ErrorKind::AddrNotAvailable);
        let expected_detail = error.to_string();
        let toast = unbound_toast(&[(missing, error)]).expect("an unbound address is reported");
        assert_eq!(toast.level, "warning");
        assert!(toast.message.contains(MISSING_ADDR), "{}", toast.message);
        assert!(
            toast
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains(&expected_detail)),
            "{:?}",
            toast.detail
        );
    }

    #[test]
    fn a_remote_address_alone_still_gets_a_local_listener() {
        let missing: IpAddr = MISSING_ADDR.parse().unwrap();
        assert_eq!(
            normalize_bind_addrs(vec![missing]),
            vec![IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), missing]
        );
    }

    #[tokio::test]
    async fn unbound_address_binds_once_it_becomes_available() {
        let (addr, occupant, _hold) = occupied_loopback_port().await;
        let mut pending = vec![PendingAddr {
            addr: addr.ip(),
            last_error: std::io::ErrorKind::AddrNotAvailable,
        }];

        assert!(bind_unbound(&mut pending, addr.port()).await.is_empty());
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].last_error, std::io::ErrorKind::AddrInUse);

        drop(occupant);
        let bound = bind_unbound(&mut pending, addr.port()).await;
        assert_eq!(bound.len(), 1);
        assert!(pending.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn retry_serves_a_recovered_address_and_stops_on_shutdown() {
        let (addr, occupant, _hold) = occupied_loopback_port().await;
        let app = axum::Router::new().route("/health", axum::routing::get(|| async { "ok" }));
        let (toast_tx, mut toasts) = tokio::sync::broadcast::channel(4);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let in_use = std::io::Error::from(std::io::ErrorKind::AddrInUse);
        let retry = tokio::spawn(retry_unbound(
            vec![(addr.ip(), in_use)],
            addr.port(),
            app,
            None,
            Arc::new(toast_tx),
            shutdown_rx,
        ));

        drop(occupant);
        let toast = toasts.recv().await.expect("a recovery toast");
        assert!(toast.message.contains("127.0.0.1"), "{}", toast.message);

        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        tokio::io::AsyncWriteExt::write_all(
            &mut stream,
            b"GET /health HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\r\n",
        )
        .await
        .unwrap();
        let mut response = String::new();
        tokio::io::AsyncReadExt::read_to_string(&mut stream, &mut response)
            .await
            .unwrap();
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");

        shutdown_tx.send(true).unwrap();
        retry.await.expect("the retry task ends on shutdown");
    }

    #[tokio::test(start_paused = true)]
    async fn retry_stops_on_shutdown_while_an_address_is_still_missing() {
        let (toast_tx, _toasts) = tokio::sync::broadcast::channel(4);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let missing = unbindable_addr();
        let retry = tokio::spawn(retry_unbound(
            vec![(
                missing,
                std::io::Error::from(std::io::ErrorKind::AddrNotAvailable),
            )],
            19100,
            axum::Router::new(),
            None,
            Arc::new(toast_tx),
            shutdown_rx,
        ));

        tokio::time::sleep(UNBOUND_RETRY_INTERVAL * 3).await;
        shutdown_tx.send(true).unwrap();
        retry.await.expect("the retry task ends on shutdown");
    }

    #[test]
    fn tls_plaintext_compatibility_is_loopback_only() {
        assert!(tls_listener_allows_plaintext("127.0.0.1".parse().unwrap()));
        assert!(tls_listener_allows_plaintext("::1".parse().unwrap()));
        assert!(!tls_listener_allows_plaintext("0.0.0.0".parse().unwrap()));
        assert!(!tls_listener_allows_plaintext(
            "192.168.1.20".parse().unwrap()
        ));
    }
}
