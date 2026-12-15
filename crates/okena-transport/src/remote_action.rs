//! Shared async and blocking clients for actions sent to an Okena daemon.

use crate::RemoteConnectionConfig;
use okena_core::api::ActionRequest;
#[cfg(feature = "blocking-http")]
use okena_core::api::FileDownloadRequest;
#[cfg(feature = "blocking-http")]
use std::sync::{Arc, OnceLock};

#[cfg(feature = "cancellable-http")]
const CANCELLATION_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(25);

/// Total request timeout for "fast" actions (terminal control, listings,
/// metadata). 10 s is generous for these; longer would mask real failures.
const FAST_TIMEOUT_SECS: u64 = 10;

/// Total request timeout for byte-payload reads (ReadFileBytes). A 20 MB
/// image base64-encodes to ~27 MB; over a 5 Mbit/s link that's ~45 s on the
/// wire alone, which would time out the fast client with no useful signal.
const BYTES_TIMEOUT_SECS: u64 = 90;

/// Total request timeout for repository content searches. Unlike metadata
/// actions, these may need to walk and inspect an entire large checkout.
const SEARCH_TIMEOUT_SECS: u64 = 90;

/// Total request timeout for synchronous filesystem mutations. Direct
/// worktree removal may run two sequential five-minute close hooks before Git.
const LONG_MUTATION_TIMEOUT_SECS: u64 = 11 * 60;

const ACTIONS_PATH: &str = "/v1/actions";
#[cfg(feature = "blocking-http")]
const DOWNLOAD_PATH: &str = "/v1/files/download";

/// Hard ceiling on response body size accepted by the remote bridge. Cuts
/// off arbitrarily large or runaway responses before they're buffered into
/// memory (peak resident is ~4× the file size while the base64 + JSON +
/// decoded Vec all co-exist). Mirrors the server-side cap in
/// `src/workspace/actions/execute/files.rs`.
const MAX_RESPONSE_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActionClientKind {
    Fast,
    Bytes,
    Search,
    LongMutation,
}

fn client_kind_for(action: &ActionRequest) -> ActionClientKind {
    match action {
        ActionRequest::ReadFileBytes { .. }
        | ActionRequest::ReadTerminalFileBytes { .. }
        | ActionRequest::ReadPathFileBytes { .. } => ActionClientKind::Bytes,
        ActionRequest::SearchContent { .. } | ActionRequest::SearchPathContent { .. } => {
            ActionClientKind::Search
        }
        // A waited create replies after `git fetch` + checkout + hooks.
        ActionRequest::CreateWorktree { wait: true, .. }
        | ActionRequest::RemoveWorktreeProject { .. }
        | ActionRequest::ForceRemoveWorktreeProject { .. }
        | ActionRequest::RenameProjectDirectory { .. } => ActionClientKind::LongMutation,
        // Starting work on a task is the longest action there is: a live call
        // to the task provider, then a real `git worktree add` (checking out a
        // full tree) per selected project, each running its creation hooks.
        // The fast bucket's 10 s cannot cover one worktree, let alone several.
        ActionRequest::TaskStartWork { .. } => ActionClientKind::LongMutation,
        // An automation run starts a session; an intake round may start work
        // on several tickets, each the start above.
        ActionRequest::AutomationsRun { .. }
        | ActionRequest::AutomationsIntakeRun { .. }
        | ActionRequest::AutomationsApproveRun { .. }
        | ActionRequest::AutomationsSetSecret { .. }
        | ActionRequest::AutomationsIntegrations => ActionClientKind::LongMutation,
        // Setting a loop reads its PR and may arm auto-merge through `gh`.
        ActionRequest::LoopSet { .. } => ActionClientKind::LongMutation,
        // Both read the PR through `gh` on the automations loop, which may be
        // in the middle of its minute; a request also asks GitHub to change it.
        ActionRequest::PrReviewCandidates { .. } | ActionRequest::PrRequestReview { .. } => {
            ActionClientKind::LongMutation
        }
        // A start reads the project from Linear; a control may message an agent.
        ActionRequest::ProjectRunStart { .. } | ActionRequest::ProjectRunControl { .. } => {
            ActionClientKind::LongMutation
        }
        // Answered by the automations loop, which may be in the middle of
        // its minute; a tool call may start a session or cut a worktree.
        ActionRequest::OrchestratorTool { .. }
        | ActionRequest::OrchestratorOpen
        | ActionRequest::OrchestratorStatus => ActionClientKind::LongMutation,
        // A handover pushes and fetches a snapshot of the checkout and cuts a
        // worktree on the other machine, hooks and all.
        ActionRequest::AgentHandover { .. }
        | ActionRequest::AgentHandoverUpload { .. }
        | ActionRequest::AgentHandoverReceive { .. }
        | ActionRequest::AgentHandoverAttach { .. } => ActionClientKind::LongMutation,
        // A join replies with its job id at once, but reads `settings.json`
        // first; removing a machine writes it. Listing reads it too.
        ActionRequest::MachineJoin { .. } | ActionRequest::MachineRemove { .. } => {
            ActionClientKind::LongMutation
        }
        // The setup checklist waits on `gh auth status`, which asks GitHub.
        ActionRequest::MachineSetupStatus => ActionClientKind::LongMutation,
        // Each secret file is a call to 1Password, up to 15 s.
        ActionRequest::WorktreeSetupSyncSecrets { .. } => ActionClientKind::LongMutation,
        // Applying a setup file waits for its clones (the daemon stops
        // waiting after nine minutes); a dry run and an export run `gh` and
        // `git` like the checklist.
        ActionRequest::MachineSetupApply { .. } | ActionRequest::MachineSetupExport => {
            ActionClientKind::LongMutation
        }
        // An import applies a setup file, then adds worktrees, checks a
        // Linear key and calls cmd-twr's local API.
        ActionRequest::MachineImport { .. } => ActionClientKind::LongMutation,
        // A preview asks GitHub through `gh`, several calls; a refresh reads
        // them again.
        ActionRequest::TestEnvStart {
            target: okena_core::test_env::Target::Preview,
            ..
        }
        | ActionRequest::TestEnvStatus { refresh: true, .. }
        // Finishing a detection starts every environment waiting on it.
        | ActionRequest::TestEnvPropose { done: true, .. } => ActionClientKind::LongMutation,
        // Adopting a conversation creates a project, which runs the user's
        // project-creation hooks.
        ActionRequest::AgentAdoptSession { .. } => ActionClientKind::LongMutation,
        // Drafting in the Library — a spec change, a knowledge entry — creates
        // a project, which runs the user's project-creation hooks, and
        // launches an agent. Hooks are arbitrary shell with no bound, so the
        // fast bucket is the wrong budget. Refining an open document is the
        // same shape.
        ActionRequest::LibraryDraft { .. } | ActionRequest::LibraryRefineDocument { .. } => {
            ActionClientKind::LongMutation
        }
        // Starting a spec creates a project (the user's hooks) and launches
        // an agent, like a Library draft; its status runs `git show`.
        // A studio reads the change the same way.
        ActionRequest::SpecBuildStart { .. }
        | ActionRequest::SpecChangeStatus { .. }
        | ActionRequest::SpecChangeLocate { .. }
        | ActionRequest::AgentStudio { .. } => ActionClientKind::LongMutation,
        // Detection reads git, GitHub and Linear before it answers; a link
        // may look its ticket up; candidates list Linear; turning a session
        // into a spec or task starts an agent like a spec does.
        ActionRequest::SpecDetect { .. }
        | ActionRequest::SpecLinkSet { .. }
        | ActionRequest::SpecCandidates { .. }
        | ActionRequest::SpecFromSession { .. } => ActionClientKind::LongMutation,
        // Adding or removing an origin, whatever its type. A clone is
        // network-bound and unbounded; setup runs `git init` and a commit,
        // which may run the user's commit hooks; and every change to a spec
        // origin may wait up to 5 s on the registry lock an `openspec` command
        // is holding.
        ActionRequest::LibraryStoreClone { .. }
        | ActionRequest::LibraryStoreSetup { .. }
        | ActionRequest::LibraryStoreRegister { .. }
        | ActionRequest::LibraryStoreUnregister { .. }
        | ActionRequest::LibrarySetDefaultStore { .. } => ActionClientKind::LongMutation,
        // An origin's git: a push is network-bound and unbounded, a pull
        // fetches first, and a commit runs the user's commit hooks.
        ActionRequest::LibraryStoreFetch { .. }
        | ActionRequest::LibraryStorePull { .. }
        | ActionRequest::LibraryStoreCommit { .. }
        | ActionRequest::LibraryStorePush { .. } => ActionClientKind::LongMutation,
        // Same shape as drafting in the Library: creates a project, runs its
        // hooks, and launches an agent. Hooks are arbitrary shell with no bound.
        ActionRequest::AgentStartSession { .. } | ActionRequest::AgentStartInGroup { .. } => {
            ActionClientKind::LongMutation
        }
        // A review tells agents and may post to Linear; a create may start
        // an agent; a share uploads every screen.
        ActionRequest::WireframeReview { .. }
        | ActionRequest::WireframeCreate { .. }
        | ActionRequest::WireframeShare { .. }
        | ActionRequest::WireframeOpen { .. } => ActionClientKind::LongMutation,
        // Installing clones and may build from source for minutes; an
        // action may start an agent; an agent's destructive call waits for
        // the user for up to ten minutes.
        ActionRequest::ExtensionPreview { .. }
        | ActionRequest::ExtensionInstall { .. }
        | ActionRequest::ExtensionPreviewUpdate { .. }
        | ActionRequest::ExtensionUpdate { .. }
        | ActionRequest::ExtensionReload { .. }
        | ActionRequest::ExtensionCheckUpdates
        | ActionRequest::ExtensionRunAction { .. }
        | ActionRequest::ExtensionAgentCall { .. } => ActionClientKind::LongMutation,
        ActionRequest::ExtensionQuery { .. } => ActionClientKind::Search,
        // Same again: a scan creates a session project, runs its hooks, and
        // launches an agent. Reading a map stays in the fast bucket — one
        // small file.
        ActionRequest::ProjectScan { .. } | ActionRequest::ProjectsScan { .. } => {
            ActionClientKind::LongMutation
        }
        // Reads the map of every repository okena has open.
        ActionRequest::ProjectLinks => ActionClientKind::Search,
        // A listing runs `git status` in every origin's checkout, a tree reads
        // the head of every entry and a search reads every file of every
        // origin: more than the fast bucket allows on a large one.
        // A context search runs discovery and reads the roots it has not
        // cached yet: a first search over a large workspace outlasts the fast
        // bucket.
        ActionRequest::LibraryOrigins
        | ActionRequest::LibraryTree { .. }
        | ActionRequest::LibrarySearch { .. }
        | ActionRequest::ContextSearch { .. } => ActionClientKind::Search,
        // Task-provider calls cross the internet. The provider's own HTTP
        // timeout is 20 s, so the fast bucket would abandon the request before
        // the provider had given up — reporting a transport failure for what is
        // really a slow API.
        ActionRequest::TasksList { .. }
        | ActionRequest::TasksConnectApiKey { .. }
        // Creating a task is several round-trips — resolve the team, resolve
        // or create the kind label, then the mutation — so it needs the same
        // budget as the reads.
        | ActionRequest::TaskContainers { .. }
        | ActionRequest::TaskCreate { .. }
        | ActionRequest::TaskChildren { .. }
        // Edits resolve before they write (a key to an id, a category to a
        // team's own state), and a state change reads the task back after.
        | ActionRequest::TaskGet { .. }
        | ActionRequest::TaskUpdate { .. }
        | ActionRequest::TaskSetState { .. }
        | ActionRequest::TaskComment { .. }
        | ActionRequest::TaskGetMany { .. }
        | ActionRequest::TaskGroupList { .. }
        | ActionRequest::TaskGroupDetail { .. }
        | ActionRequest::TaskMemberGroups { .. } => ActionClientKind::Search,
        _ => ActionClientKind::Fast,
    }
}

fn timeout_for(action: &ActionRequest) -> u64 {
    match client_kind_for(action) {
        ActionClientKind::Fast => FAST_TIMEOUT_SECS,
        ActionClientKind::Bytes => BYTES_TIMEOUT_SECS,
        ActionClientKind::Search => SEARCH_TIMEOUT_SECS,
        ActionClientKind::LongMutation => LONG_MUTATION_TIMEOUT_SECS,
    }
}

fn action_url(base_url: &str) -> String {
    format!("{base_url}{ACTIONS_PATH}")
}

#[cfg(feature = "blocking-http")]
type ClientAndUrl = (reqwest::blocking::Client, String);

#[cfg(feature = "cancellable-http")]
type AsyncClientAndUrl = (reqwest::Client, String);

#[cfg(feature = "blocking-http")]
struct RemoteActionClientInner {
    config: RemoteConnectionConfig,
    token: String,
    fast: OnceLock<Result<ClientAndUrl, String>>,
    bytes: OnceLock<Result<ClientAndUrl, String>>,
    search: OnceLock<Result<ClientAndUrl, String>>,
    long_mutation: OnceLock<Result<ClientAndUrl, String>>,
    download: OnceLock<Result<ClientAndUrl, String>>,
    #[cfg(feature = "cancellable-http")]
    async_search: OnceLock<Result<AsyncClientAndUrl, String>>,
}

/// Cloneable blocking action client backed by one complete connection config.
/// Every value-returning provider uses this type so local sockets, TLS scheme,
/// certificate pinning, auth, and timeouts cannot diverge between features.
#[derive(Clone)]
#[cfg(feature = "blocking-http")]
pub struct RemoteActionClient {
    inner: Arc<RemoteActionClientInner>,
}

#[cfg(feature = "blocking-http")]
impl RemoteActionClient {
    pub fn new(config: RemoteConnectionConfig, token: String) -> Self {
        Self {
            inner: Arc::new(RemoteActionClientInner {
                config,
                token,
                fast: OnceLock::new(),
                bytes: OnceLock::new(),
                search: OnceLock::new(),
                long_mutation: OnceLock::new(),
                download: OnceLock::new(),
                #[cfg(feature = "cancellable-http")]
                async_search: OnceLock::new(),
            }),
        }
    }

    /// Whether `other` is a clone of this client: the same connection.
    pub fn same_connection(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Post an action and return its optional JSON payload.
    pub fn post_action(&self, action: ActionRequest) -> Result<Option<serde_json::Value>, String> {
        let transport = match client_kind_for(&action) {
            ActionClientKind::Fast => &self.inner.fast,
            ActionClientKind::Bytes => &self.inner.bytes,
            ActionClientKind::Search => &self.inner.search,
            ActionClientKind::LongMutation => &self.inner.long_mutation,
        };
        let timeout = std::time::Duration::from_secs(timeout_for(&action));
        let client_and_url = transport.get_or_init(|| {
            crate::remote_http::blocking_client_and_url(&self.inner.config, ACTIONS_PATH, timeout)
        });
        let (client, url) = match client_and_url {
            Ok(client_and_url) => client_and_url,
            Err(error) => return Err(error.clone()),
        };
        post_action_inner(client, url, &self.inner.token, action)
    }

    pub fn connection_id(&self) -> &str {
        &self.inner.config.id
    }

    pub fn connection_name(&self) -> &str {
        &self.inner.config.name
    }

    pub fn is_local_daemon(&self) -> bool {
        self.inner.config.id == crate::LOCAL_DAEMON_CONNECTION_ID
    }

    /// Stream a daemon-side file directly into a local writer.
    pub fn download_file(
        &self,
        request: &FileDownloadRequest,
        writer: &mut dyn std::io::Write,
    ) -> Result<(), String> {
        let client_and_url = self.inner.download.get_or_init(|| {
            crate::remote_http::blocking_client_and_url(
                &self.inner.config,
                DOWNLOAD_PATH,
                std::time::Duration::from_secs(30 * 60),
            )
        });
        let (client, url) = match client_and_url {
            Ok(client_and_url) => client_and_url,
            Err(error) => return Err(error.clone()),
        };
        let mut response = client
            .post(url)
            .bearer_auth(&self.inner.token)
            .json(request)
            .send()
            .map_err(|error| format!("Download request failed: {error}"))?;
        if !response.status().is_success() {
            let status = response.status();
            let message = response
                .text()
                .unwrap_or_else(|_| "download failed".to_string());
            return Err(format!("Download failed ({status}): {message}"));
        }
        std::io::copy(&mut response, writer)
            .map(|_| ())
            .map_err(|error| format!("Cannot save downloaded file: {error}"))
    }

    /// Post a content search while observing the request-local cancellation flag.
    ///
    /// The HTTP future runs on a shared async runtime, while this blocking API
    /// waits through a bounded channel so synchronous filesystem providers can
    /// still cancel an in-flight request. Dropping the future closes the HTTP
    /// response and, in turn, the daemon bridge reply receiver.
    #[cfg(feature = "cancellable-http")]
    pub fn post_action_cancellable(
        &self,
        action: ActionRequest,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<Option<serde_json::Value>, String> {
        if !matches!(
            action,
            ActionRequest::SearchContent { .. } | ActionRequest::SearchPathContent { .. }
        ) {
            return Err("cancellable remote actions only support content search".to_string());
        }
        if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("content search cancelled".to_string());
        }

        let runtime = cancellable_runtime()?;
        let client_and_url = self
            .inner
            .async_search
            .get_or_init(|| crate::remote_http::async_client_and_url(&self.inner.config, ""));
        let (client, url) = match client_and_url {
            Ok((client, url)) => (client.clone(), url.clone()),
            Err(error) => return Err(error.clone()),
        };
        let token = self.inner.token.clone();
        let timeout = std::time::Duration::from_secs(timeout_for(&action));
        let (result_tx, result_rx) = std::sync::mpsc::sync_channel(1);
        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
        let mut cancellation = RequestCancellation::new(cancel_tx);

        runtime.spawn(async move {
            let request = post_action_async_with_client(&client, &url, &token, action);
            let result = await_cancellable_request(request, cancel_rx, timeout).await;
            let _ = result_tx.send(result);
        });

        loop {
            match result_rx.recv_timeout(CANCELLATION_POLL_INTERVAL) {
                Ok(result) => {
                    cancellation.disarm();
                    return result;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                        cancellation.cancel();
                        return result_rx
                            .recv_timeout(std::time::Duration::from_secs(1))
                            .unwrap_or_else(|_| {
                                Err("content search cancellation failed".to_string())
                            });
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    cancellation.disarm();
                    return Err("content search request task stopped".to_string());
                }
            }
        }
    }
}

#[cfg(feature = "cancellable-http")]
fn cancellable_runtime() -> Result<&'static tokio::runtime::Handle, String> {
    static RUNTIME: OnceLock<Result<tokio::runtime::Runtime, String>> = OnceLock::new();
    match RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .thread_name("okena-remote-search")
            .build()
            .map_err(|error| format!("Cannot initialise content search runtime: {error}"))
    }) {
        Ok(runtime) => Ok(runtime.handle()),
        Err(error) => Err(error.clone()),
    }
}

#[cfg(feature = "cancellable-http")]
struct RequestCancellation(Option<tokio::sync::oneshot::Sender<()>>);

#[cfg(feature = "cancellable-http")]
impl RequestCancellation {
    fn new(sender: tokio::sync::oneshot::Sender<()>) -> Self {
        Self(Some(sender))
    }

    fn cancel(&mut self) {
        if let Some(sender) = self.0.take() {
            let _ = sender.send(());
        }
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

#[cfg(feature = "cancellable-http")]
impl Drop for RequestCancellation {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(feature = "cancellable-http")]
async fn await_cancellable_request<F, T>(
    request: F,
    cancel_rx: tokio::sync::oneshot::Receiver<()>,
    timeout: std::time::Duration,
) -> Result<T, String>
where
    F: std::future::Future<Output = Result<T, String>>,
{
    tokio::select! {
        result = request => result,
        _ = cancel_rx => Err("content search cancelled".to_string()),
        _ = tokio::time::sleep(timeout) => Err("content search request timed out".to_string()),
    }
}

/// `POST /v1/usage/refresh`: ask the server to refetch agent usage for one
/// provider (`None` = all enabled). The server throttles, answers with its
/// current snapshot immediately, and pushes the fetched result over the WS
/// (`usage_changed`).
#[cfg(feature = "client")]
pub async fn request_usage_refresh_async(
    config: &RemoteConnectionConfig,
    token: &str,
    provider: Option<okena_core::api::ApiUsageProvider>,
) -> Result<okena_core::api::ApiUsage, String> {
    let (client, url) = crate::remote_http::async_client_and_url(config, "/v1/usage/refresh")?;
    let response = client
        .post(url)
        .bearer_auth(token)
        .json(&okena_core::api::UsageRefreshRequest { provider })
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| format!("HTTP request failed: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("Server returned {status}"));
    }
    response
        .json()
        .await
        .map_err(|e| format!("Failed to parse response: {e}"))
}

/// Post an action asynchronously using the same connection-aware transport and
/// response contract as [`RemoteActionClient`].
#[cfg(feature = "client")]
pub async fn post_action_async(
    config: &RemoteConnectionConfig,
    token: &str,
    action: ActionRequest,
) -> Result<Option<serde_json::Value>, String> {
    let (client, base_url) = crate::remote_http::async_client_and_url(config, "")?;
    post_action_async_with_client(&client, &base_url, token, action).await
}

/// Post through an already-selected async client. Connection setup uses this
/// while it is still negotiating the final config, but keeps action response
/// parsing and size limits on the same path as every other caller.
#[cfg(any(feature = "client", feature = "cancellable-http"))]
pub async fn post_action_async_with_client(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    action: ActionRequest,
) -> Result<Option<serde_json::Value>, String> {
    let url = action_url(base_url);
    let mut response = client
        .post(url)
        .bearer_auth(token)
        .json(&action)
        .timeout(std::time::Duration::from_secs(timeout_for(&action)))
        .send()
        .await
        .map_err(|e| format!("HTTP request failed: {e}"))?;

    let status = response.status();
    let body = read_limited_body_async(&mut response).await?;
    parse_action_response(status, &body)
}

#[cfg(any(feature = "client", feature = "cancellable-http"))]
async fn read_limited_body_async(response: &mut reqwest::Response) -> Result<Vec<u8>, String> {
    reject_declared_oversize(response.content_length())?;
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| format!("Failed to read response: {e}"))?
    {
        if body.len() + chunk.len() > MAX_RESPONSE_BYTES as usize {
            return Err(response_too_large_error());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Failure of a JSON request to a daemon route outside `/v1/actions`.
#[cfg(feature = "client")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JsonRequestError {
    /// The server answered with a non-success status; `body` is its text.
    Status { status: u16, body: String },
    /// The request could not be sent, or its response could not be read or parsed.
    Transport(String),
}

#[cfg(feature = "client")]
impl std::fmt::Display for JsonRequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Status { status, body } => write!(f, "Server returned {status}: {body}"),
            Self::Transport(message) => write!(f, "{message}"),
        }
    }
}

/// `GET` a JSON route with the connection's transport policy and bearer token.
/// Path segments and query values are percent-encoded, so ids can be passed
/// as they are.
#[cfg(feature = "client")]
pub async fn get_json_async<T: serde::de::DeserializeOwned>(
    config: &RemoteConnectionConfig,
    token: &str,
    segments: &[&str],
    query: &[(&str, &str)],
) -> Result<T, JsonRequestError> {
    let (client, origin) = crate::remote_http::async_client_and_url(config, "")
        .map_err(JsonRequestError::Transport)?;
    let url = route_url(&origin, segments, query).map_err(JsonRequestError::Transport)?;
    send_json_request(client.get(url), token, FAST_TIMEOUT).await
}

/// `POST` a JSON body to a route; see [`get_json_async`].
#[cfg(feature = "client")]
pub async fn post_json_async<T: serde::de::DeserializeOwned, B: serde::Serialize + ?Sized>(
    config: &RemoteConnectionConfig,
    token: &str,
    segments: &[&str],
    body: &B,
) -> Result<T, JsonRequestError> {
    let (client, origin) = crate::remote_http::async_client_and_url(config, "")
        .map_err(JsonRequestError::Transport)?;
    let url = route_url(&origin, segments, &[]).map_err(JsonRequestError::Transport)?;
    send_json_request(client.post(url).json(body), token, FAST_TIMEOUT).await
}

/// `POST` raw bytes (a file upload) to a route and parse its JSON answer; see
/// [`get_json_async`]. `headers` are added as they are.
#[cfg(feature = "client")]
pub async fn post_bytes_async<T: serde::de::DeserializeOwned>(
    config: &RemoteConnectionConfig,
    token: &str,
    segments: &[&str],
    headers: &[(&str, &str)],
    body: Vec<u8>,
) -> Result<T, JsonRequestError> {
    let (client, origin) = crate::remote_http::async_client_and_url(config, "")
        .map_err(JsonRequestError::Transport)?;
    let url = route_url(&origin, segments, &[]).map_err(JsonRequestError::Transport)?;
    let mut request = client
        .post(url)
        .header("Content-Type", "application/octet-stream")
        .body(body);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    send_json_request(request, token, UPLOAD_TIMEOUT).await
}

#[cfg(feature = "client")]
const FAST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(FAST_TIMEOUT_SECS);
/// Long enough for tens of MiB over a phone's uplink.
#[cfg(feature = "client")]
const UPLOAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

#[cfg(feature = "client")]
fn route_url(
    origin: &str,
    segments: &[&str],
    query: &[(&str, &str)],
) -> Result<reqwest::Url, String> {
    let mut url = reqwest::Url::parse(origin)
        .map_err(|error| format!("Invalid server address {origin}: {error}"))?;
    url.path_segments_mut()
        .map_err(|()| format!("Invalid server address {origin}"))?
        .clear()
        .extend(segments);
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query);
    }
    Ok(url)
}

#[cfg(feature = "client")]
async fn send_json_request<T: serde::de::DeserializeOwned>(
    request: reqwest::RequestBuilder,
    token: &str,
    timeout: std::time::Duration,
) -> Result<T, JsonRequestError> {
    let mut response = request
        .bearer_auth(token)
        .timeout(timeout)
        .send()
        .await
        .map_err(|e| JsonRequestError::Transport(format!("HTTP request failed: {e}")))?;
    let status = response.status();
    let body = read_limited_body_async(&mut response)
        .await
        .map_err(JsonRequestError::Transport)?;
    if !status.is_success() {
        return Err(JsonRequestError::Status {
            status: status.as_u16(),
            body: String::from_utf8_lossy(&body).into_owned(),
        });
    }
    serde_json::from_slice(&body)
        .map_err(|e| JsonRequestError::Transport(format!("Failed to parse response: {e}")))
}

#[cfg(feature = "blocking-http")]
fn post_action_inner(
    client: &reqwest::blocking::Client,
    url: &str,
    token: &str,
    action: ActionRequest,
) -> Result<Option<serde_json::Value>, String> {
    let resp = client
        .post(url)
        .bearer_auth(token)
        .json(&action)
        .send()
        .map_err(|e| format!("HTTP request failed: {}", e))?;

    reject_declared_oversize(resp.content_length())?;
    let status = resp.status();
    use std::io::Read as _;
    let mut body_bytes = Vec::new();
    resp.take(MAX_RESPONSE_BYTES + 1)
        .read_to_end(&mut body_bytes)
        .map_err(|e| format!("Failed to read response: {}", e))?;
    if body_bytes.len() as u64 > MAX_RESPONSE_BYTES {
        return Err(response_too_large_error());
    }
    parse_action_response(status, &body_bytes)
}

fn reject_declared_oversize(content_length: Option<u64>) -> Result<(), String> {
    if let Some(len) = content_length
        && len > MAX_RESPONSE_BYTES
    {
        return Err(format!(
            "Response too large ({:.1} MB). Max {} MB.",
            len as f64 / 1024.0 / 1024.0,
            MAX_RESPONSE_BYTES / 1024 / 1024
        ));
    }
    Ok(())
}

fn response_too_large_error() -> String {
    format!(
        "Response too large (>{} MB).",
        MAX_RESPONSE_BYTES / 1024 / 1024
    )
}

fn parse_action_response(
    status: reqwest::StatusCode,
    body_bytes: &[u8],
) -> Result<Option<serde_json::Value>, String> {
    if !status.is_success() {
        return Err(format!(
            "Server returned {status}: {}",
            String::from_utf8_lossy(body_bytes)
        ));
    }
    let body: serde_json::Value = serde_json::from_slice(body_bytes)
        .map_err(|e| format!("Failed to parse response: {}", e))?;

    if let Some(error) = body.get("error").and_then(|e| e.as_str()) {
        return Err(error.to_string());
    }

    // Server returns {"ok": true} for void (None-payload) actions.
    if body.get("ok").is_some() {
        return Ok(None);
    }

    Ok(Some(body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "cancellable-http")]
    use std::sync::atomic::{AtomicBool, Ordering};

    fn search_action() -> ActionRequest {
        ActionRequest::SearchContent {
            project_id: "project".to_string(),
            query: "needle".to_string(),
            case_sensitive: false,
            mode: "literal".to_string(),
            max_results: 1000,
            file_glob: None,
            context_lines: 0,
            show_ignored: false,
        }
    }

    fn path_search_action() -> ActionRequest {
        ActionRequest::SearchPathContent {
            root: "/project".to_string(),
            query: "needle".to_string(),
            case_sensitive: false,
            mode: "literal".to_string(),
            max_results: 1000,
            file_glob: None,
            context_lines: 0,
            show_ignored: false,
        }
    }

    fn remove_worktree_action() -> ActionRequest {
        ActionRequest::RemoveWorktreeProject {
            project_id: "project".to_string(),
            force: false,
        }
    }

    fn rename_project_directory_action() -> ActionRequest {
        ActionRequest::RenameProjectDirectory {
            project_id: "project".to_string(),
            new_name: "renamed".to_string(),
        }
    }

    fn ordinary_fast_action() -> ActionRequest {
        ActionRequest::ReadFile {
            project_id: "project".to_string(),
            relative_path: "README.md".to_string(),
        }
    }

    #[cfg(feature = "cancellable-http")]
    fn remote_config(port: u16) -> RemoteConnectionConfig {
        RemoteConnectionConfig {
            id: "test".to_string(),
            name: "Test".to_string(),
            host: "127.0.0.1".to_string(),
            port,
            saved_token: None,
            token_obtained_at: None,
            tls: false,
            pinned_cert_sha256: None,
            local_endpoint: None,
            ssh: None,
        }
    }

    #[test]
    fn content_search_uses_long_timeout() {
        assert_eq!(timeout_for(&search_action()), SEARCH_TIMEOUT_SECS);
        assert_eq!(timeout_for(&path_search_action()), SEARCH_TIMEOUT_SECS);
        assert_eq!(SEARCH_TIMEOUT_SECS, 90);
    }

    #[cfg(feature = "cancellable-http")]
    #[test]
    fn cancellable_client_accepts_path_content_search() {
        let client = RemoteActionClient::new(remote_config(1), "token".to_string());
        let cancelled = AtomicBool::new(true);

        let error = client
            .post_action_cancellable(path_search_action(), &cancelled)
            .unwrap_err();

        assert_eq!(error, "content search cancelled");
    }

    #[test]
    fn synchronous_long_mutations_use_dedicated_clients() {
        for action in [remove_worktree_action(), rename_project_directory_action()] {
            assert_eq!(client_kind_for(&action), ActionClientKind::LongMutation);
            assert_eq!(timeout_for(&action), LONG_MUTATION_TIMEOUT_SECS);
        }
        assert_eq!(LONG_MUTATION_TIMEOUT_SECS, 660);
    }

    #[test]
    fn only_a_waited_worktree_create_waits_long() {
        let create = |wait| ActionRequest::CreateWorktree {
            project_id: "p1".into(),
            branch: "feature".into(),
            create_branch: true,
            window: None,
            layout: None,
            terminal_name: None,
            wait,
            start_page: false,
        };
        assert_eq!(
            client_kind_for(&create(true)),
            ActionClientKind::LongMutation
        );
        assert_eq!(client_kind_for(&create(false)), ActionClientKind::Fast);
    }

    #[test]
    fn ordinary_actions_keep_the_fast_timeout() {
        let action = ordinary_fast_action();
        assert_eq!(client_kind_for(&action), ActionClientKind::Fast);
        assert_eq!(timeout_for(&action), FAST_TIMEOUT_SECS);
        assert_eq!(FAST_TIMEOUT_SECS, 10);
    }

    #[test]
    fn action_posts_use_the_canonical_route() {
        assert_eq!(ACTIONS_PATH, "/v1/actions");
        assert_eq!(
            action_url("https://okena.example"),
            "https://okena.example/v1/actions"
        );
    }

    #[test]
    fn content_search_has_a_dedicated_cached_client() {
        assert_eq!(client_kind_for(&search_action()), ActionClientKind::Search);
        assert_eq!(
            client_kind_for(&ordinary_fast_action()),
            ActionClientKind::Fast
        );
        assert_eq!(
            client_kind_for(&ActionRequest::ReadFileBytes {
                project_id: "project".to_string(),
                relative_path: "image.png".to_string(),
            }),
            ActionClientKind::Bytes
        );
        assert_eq!(
            client_kind_for(&ActionRequest::ReadTerminalFileBytes {
                terminal_id: "terminal-1".into(),
                path: "/tmp/image.png".into(),
            }),
            ActionClientKind::Bytes
        );
        assert_eq!(
            client_kind_for(&ActionRequest::ReadPathFileBytes {
                root: "/tmp".into(),
                relative_path: "image.png".into(),
            }),
            ActionClientKind::Bytes
        );
    }

    #[cfg(feature = "client")]
    #[test]
    fn route_url_percent_encodes_segments_and_query() {
        let url = route_url(
            "http://okena.local",
            &["v1", "claude", "terminals", "a/b c", "transcript"],
            &[("cursor", "7"), ("session_id", "s&1")],
        )
        .unwrap();
        assert_eq!(
            url.as_str(),
            "http://okena.local/v1/claude/terminals/a%2Fb%20c/transcript?cursor=7&session_id=s%261"
        );
    }

    /// Serves one HTTP request with `response` and returns the request head.
    #[cfg(feature = "client")]
    fn serve_once(response: &'static str) -> (u16, std::thread::JoinHandle<String>) {
        use std::io::{Read as _, Write as _};

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0_u8; 1024];
            loop {
                let read = stream.read(&mut buffer).unwrap();
                request.extend_from_slice(&buffer[..read]);
                let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") else {
                    continue;
                };
                let head = String::from_utf8(request[..end].to_vec()).unwrap();
                let content_length = head
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                if request.len() >= end + 4 + content_length {
                    stream.write_all(response.as_bytes()).unwrap();
                    return head;
                }
            }
        });
        (port, server)
    }

    #[cfg(feature = "client")]
    fn plain_config(port: u16) -> RemoteConnectionConfig {
        RemoteConnectionConfig {
            id: "test".to_string(),
            name: "Test".to_string(),
            host: "127.0.0.1".to_string(),
            port,
            saved_token: None,
            token_obtained_at: None,
            tls: false,
            pinned_cert_sha256: None,
            local_endpoint: None,
            ssh: None,
        }
    }

    #[cfg(feature = "client")]
    #[tokio::test]
    async fn get_json_sends_the_bearer_token_and_parses_the_body() {
        let (port, server) = serve_once(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 11\r\nconnection: close\r\n\r\n{\"ok\":true}",
        );

        let body: serde_json::Value =
            get_json_async(&plain_config(port), "secret", &["v1", "x"], &[("a", "1")])
                .await
                .unwrap();

        assert_eq!(body, serde_json::json!({ "ok": true }));
        let head = server.join().unwrap();
        assert!(head.starts_with("GET /v1/x?a=1 HTTP/1.1"), "{head}");
        assert!(
            head.to_ascii_lowercase()
                .contains("authorization: bearer secret"),
            "{head}"
        );
    }

    #[cfg(feature = "client")]
    #[tokio::test]
    async fn post_json_reports_error_status_with_the_body_text() {
        let (port, server) = serve_once(
            "HTTP/1.1 409 Conflict\r\ncontent-type: text/plain\r\ncontent-length: 4\r\nconnection: close\r\n\r\nbusy",
        );

        let error = post_json_async::<serde_json::Value, _>(
            &plain_config(port),
            "secret",
            &["v1", "x"],
            &serde_json::json!({ "text": "hi" }),
        )
        .await
        .unwrap_err();

        assert_eq!(
            error,
            JsonRequestError::Status {
                status: 409,
                body: "busy".to_string(),
            }
        );
        assert!(server.join().unwrap().starts_with("POST /v1/x HTTP/1.1"));
    }

    #[cfg(feature = "cancellable-http")]
    struct PendingRequest {
        dropped: Arc<AtomicBool>,
    }

    #[cfg(feature = "cancellable-http")]
    impl std::future::Future for PendingRequest {
        type Output = Result<(), String>;

        fn poll(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Self::Output> {
            std::task::Poll::Pending
        }
    }

    #[cfg(feature = "cancellable-http")]
    impl Drop for PendingRequest {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::Relaxed);
        }
    }

    #[cfg(feature = "cancellable-http")]
    #[tokio::test]
    async fn cancellation_drops_the_request_future() {
        let dropped = Arc::new(AtomicBool::new(false));
        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
        let request = PendingRequest {
            dropped: dropped.clone(),
        };

        cancel_tx.send(()).unwrap();
        let error =
            await_cancellable_request(request, cancel_rx, std::time::Duration::from_secs(3600))
                .await
                .unwrap_err();

        assert_eq!(error, "content search cancelled");
        assert!(dropped.load(Ordering::Relaxed));
    }

    #[cfg(feature = "cancellable-http")]
    #[tokio::test]
    async fn timeout_drops_the_request_future() {
        let dropped = Arc::new(AtomicBool::new(false));
        let (_cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
        let request = PendingRequest {
            dropped: dropped.clone(),
        };

        let error =
            await_cancellable_request(request, cancel_rx, std::time::Duration::from_millis(1))
                .await
                .unwrap_err();

        assert_eq!(error, "content search request timed out");
        assert!(dropped.load(Ordering::Relaxed));
    }

    #[cfg(feature = "cancellable-http")]
    #[test]
    fn blocking_facade_closes_the_in_flight_request_on_cancellation() {
        use std::io::Read as _;

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (request_started_tx, request_started_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0_u8; 1024];
            loop {
                let read = stream.read(&mut buffer).unwrap();
                request.extend_from_slice(&buffer[..read]);
                if let Some(header_end) =
                    request.windows(4).position(|window| window == b"\r\n\r\n")
                {
                    let headers = std::str::from_utf8(&request[..header_end]).unwrap();
                    let content_length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if request.len() >= header_end + 4 + content_length {
                        break;
                    }
                }
            }
            let request_line = std::str::from_utf8(&request)
                .unwrap()
                .lines()
                .next()
                .unwrap();
            assert_eq!(request_line, "POST /v1/actions HTTP/1.1");
            request_started_tx.send(()).unwrap();
            stream.read(&mut buffer).unwrap_or_default() == 0
        });

        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = cancelled.clone();
        let client = RemoteActionClient::new(remote_config(port), "token".to_string());
        let request = std::thread::spawn(move || {
            client.post_action_cancellable(search_action(), &worker_cancelled)
        });

        request_started_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        cancelled.store(true, Ordering::Relaxed);
        let error = request.join().unwrap().unwrap_err();

        assert_eq!(error, "content search cancelled");
        assert!(
            server.join().unwrap(),
            "cancelled request must close its socket"
        );
    }
}

#[cfg(test)]
mod action_timeout_tests {
    use super::{ActionClientKind, client_kind_for, timeout_for};
    use okena_core::api::ActionRequest;

    fn start_work() -> ActionRequest {
        ActionRequest::TaskStartWork {
            provider: "linear".into(),
            task_external_id: "u1".into(),
            project_ids: vec!["p1".into(), "p2".into()],
            agent_root: None,
            branch: None,
            agent_command: None,
            model: None,
            note: None,
            coordinate: false,
            also: Vec::new(),
            siblings: Vec::new(),
            branches: Default::default(),
            hand_picked: false,
            context: Vec::new(),
            started_by: None,
            claim: Default::default(),
            claim_note: None,
        }
    }

    #[test]
    fn starting_work_gets_the_long_mutation_budget() {
        // It creates a worktree per project, each with hooks. Ten seconds is
        // not enough for one, and the failure surfaces as an opaque transport
        // error rather than anything actionable.
        assert!(matches!(
            client_kind_for(&start_work()),
            ActionClientKind::LongMutation
        ));
        assert!(timeout_for(&start_work()) > 60);
    }

    #[test]
    fn drafting_and_refining_in_the_library_get_the_long_mutation_budget() {
        // Each creates a project (running its hooks) and launches an agent.
        for action in [
            ActionRequest::LibraryDraft {
                root: None,
                request: "add login".into(),
                name: None,
                agent_command: None,
                model: None,
                context: Vec::new(),
            },
            ActionRequest::LibraryRefineDocument {
                root: "knowledge:store:eng".into(),
                path: "docs/ci.md".into(),
                request: "tighten it".into(),
                agent_command: None,
                model: None,
                context: Vec::new(),
            },
        ] {
            assert!(matches!(
                client_kind_for(&action),
                ActionClientKind::LongMutation
            ));
        }
    }

    #[test]
    fn adding_an_origin_outlasts_git_and_the_registry_lock_whatever_its_type() {
        // A clone reaches a remote, setup commits (hooks may run), and a spec
        // origin may wait 5 s on a lock an `openspec` command holds.
        use okena_core::library::OriginType;
        for origin_type in OriginType::all() {
            for action in [
                ActionRequest::LibraryStoreSetup {
                    origin_type,
                    id: "team-plans".into(),
                    path: "~/openspec/team-plans".into(),
                    name: None,
                    description: None,
                    remote: None,
                    init_git: true,
                },
                ActionRequest::LibraryStoreRegister {
                    origin_type,
                    path: "~/openspec/team-plans".into(),
                    id: None,
                },
                ActionRequest::LibraryStoreClone {
                    origin_type,
                    url: "git@example.com:acme/plans.git".into(),
                    path: None,
                },
            ] {
                assert!(
                    matches!(client_kind_for(&action), ActionClientKind::LongMutation),
                    "{action:?}"
                );
            }
        }
    }

    #[test]
    fn origin_git_outlasts_the_network_and_commit_hooks() {
        // Fetch, pull and push reach a remote; commit runs the user's hooks;
        // a listing runs `git status` in every origin's checkout.
        for action in [
            ActionRequest::LibraryStoreFetch { root: "k".into() },
            ActionRequest::LibraryStorePull { root: "k".into() },
            ActionRequest::LibraryStorePush { root: "k".into() },
            ActionRequest::LibraryStoreCommit {
                root: "k".into(),
                paths: vec!["a".into()],
                message: "m".into(),
            },
        ] {
            assert!(matches!(
                client_kind_for(&action),
                ActionClientKind::LongMutation
            ));
        }
        for action in [
            ActionRequest::LibraryOrigins,
            ActionRequest::LibraryTree { root: None },
            ActionRequest::LibrarySearch {
                query: "x".into(),
                roots: Vec::new(),
                types: Vec::new(),
                kinds: Vec::new(),
            },
        ] {
            assert!(matches!(client_kind_for(&action), ActionClientKind::Search));
        }
    }

    #[test]
    fn reading_and_writing_one_file_stays_in_the_fast_bucket() {
        // One local file; borrowing a longer budget would only delay how fast
        // a broken connection is reported.
        for action in [
            ActionRequest::LibraryRead {
                root: Some("spec:store:team-plans".into()),
                path: "openspec/specs/auth/spec.md".into(),
            },
            ActionRequest::LibraryFileDelete {
                root: Some("freeform:path:/notes".into()),
                path: "old.md".into(),
            },
        ] {
            assert!(matches!(client_kind_for(&action), ActionClientKind::Fast));
        }
    }

    #[test]
    fn provider_calls_outlast_the_providers_own_timeout() {
        // The Linear client gives up at 20 s; the transport must not give up
        // first, or a slow API reads as a broken connection.
        for action in [
            ActionRequest::TasksList {
                scope: Default::default(),
                provider: "linear".into(),
            },
            ActionRequest::TasksConnectApiKey {
                provider: "linear".into(),
                api_key: "k".into(),
                organization_url: None,
            },
        ] {
            assert!(
                timeout_for(&action) > 20,
                "{action:?} must outlast the provider's own 20 s timeout"
            );
        }
    }

    #[test]
    fn ordinary_actions_stay_fast() {
        // The long budgets are opt-in; a stuck terminal action should fail
        // quickly rather than hang for eleven minutes.
        assert!(matches!(
            client_kind_for(&ActionRequest::TasksAuthStatus),
            ActionClientKind::Fast
        ));
    }
}
