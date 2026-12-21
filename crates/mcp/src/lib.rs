//! Cookie Agent's MCP client: the servers one runtime hosts, as a
//! [`ToolProvider`].
//!
//! An [`McpRegistry`] connects every enabled server eagerly, lists its tools
//! as `<server>_<tool>` with descriptions that name their server, retains
//! result media as attachments, and follows each
//! server through its states ([`McpServerState`]). A connected server that
//! drops is reconnected with the shared
//! [`ReconnectPolicy`]:
//! its tools stay published and calls fail fast with `runtime_unavailable`
//! meanwhile, and when every attempt fails its tools are dropped and the
//! failure is broadcast (`docs/site/specs/runtimes.md` section 6.4). Names
//! are unique inside one registry: a server whose generated name collides
//! with a reserved name (the hosting runtime's other tools) or with another
//! server's tool fails.
//!
//! The daemon's global runtime hosts the top-level `[mcp]` servers with one
//! registry, and each coding runtime hosts its template's servers with
//! another. OAuth for remote servers, with its credential store, exists only
//! with the `oauth` feature, which only the daemon enables; a registry opened
//! without a credential store connects every server without OAuth.

#![allow(deprecated)]

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use base64::Engine as _;
use cookie_agent_config::{LoadedMcpServer, sanitize_mcp_name as sanitize_name};
use cookie_agent_protocol::{
    DisplayBlock, Open, PersistedToolResult as ToolResult, PreparedPresentation, SafeDisplayText,
    ToolAttachment, ToolCallId, ToolEmittedContent, ToolEmittedMessage, ToolEmittedMessageRole,
    ToolHint,
};
use cookie_agent_runtime_api::{
    PreparedExecutor, PreparedTool, ProvidedToolSource, SessionToolContext, ToolCall,
    ToolCompletion, ToolConcurrency, ToolError, ToolExecutionContext, ToolPreparationContext,
    ToolProvider, ToolSpec,
    reconnect::{ReconnectOutcome, ReconnectPolicy},
};
use process_wrap::tokio::CommandWrap;
#[cfg(windows)]
use process_wrap::tokio::JobObject;
#[cfg(unix)]
use process_wrap::tokio::ProcessGroup;
use rmcp::{
    ClientHandler, ClientLifecycleMode, ClientServiceExt, Peer,
    model::{
        CallToolRequest, CallToolRequestParams, CallToolResult, ClientRequest, ContentBlock,
        CreateMessageRequestParams, CreateMessageResult, ElicitRequestParams, ElicitResult,
        ErrorCode, ErrorData, ListRootsResult, ProtocolVersion, ResourceContents, ServerResult,
        Tool,
    },
    service::{
        NotificationContext, PeerRequestOptions, RequestContext, RoleClient, RunningService,
        RxJsonRpcMessage, TxJsonRpcMessage,
    },
    transport::{StreamableHttpClientTransport, TokioChildProcess, Transport},
};
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::sync::{Mutex as AsyncMutex, Notify};
use tokio_util::sync::CancellationToken;

mod progress;

use progress::{CallProgress, ConnectionProgress};

#[cfg(feature = "oauth")]
mod oauth;

const DEFAULT_TIMEOUT_MS: u64 = 30_000;
const TOOL_LIST_DEBOUNCE: Duration = Duration::from_millis(750);
/// How long a call that stops waiting may spend telling its server so.
const MCP_CANCEL_NOTIFICATION_TIMEOUT: Duration = Duration::from_secs(1);
/// A reply can wait briefly for ordered progress, but not for a stalled sink.
const MCP_PROGRESS_DRAIN_GRACE: Duration = Duration::from_millis(250);

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum McpServerState {
    Disabled,
    Disconnected,
    Connecting,
    Connected,
    /// The connection dropped and is being re-established; the server's
    /// tools stay published and calls fail fast with `runtime_unavailable`.
    Reconnecting,
    NeedsAuth,
    Failed,
    /// No session wants the server (`docs/site/specs/session-tool-groups.md`
    /// section 10): disconnected on purpose, its last listing kept for the
    /// panels, its tools not published.
    Stopped,
}

/// An MCP server that failed to connect, or dropped and did not reconnect.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpServerFailure {
    pub server: String,
    pub reason: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct McpServerStatus {
    pub server: String,
    pub state: McpServerState,
    pub message: Option<String>,
    pub tools: Vec<String>,
    /// How many of the tools the server lists its `include_tools` and
    /// `exclude_tools` left out.
    pub filtered_tools: usize,
    /// Every tool of the last listing, by the server's own name and in its
    /// order, with whether the filters left it out.
    pub server_tools: Vec<cookie_agent_protocol::McpServerTool>,
    pub auth_in_progress: bool,
    /// The `instructions` the server sent when it last connected, cut to
    /// [`MAX_INSTRUCTIONS_CHARS`]; `None` when it sent none or its
    /// configuration sets `instructions = false`.
    pub instructions: Option<String>,
}

/// The most characters of a server's `instructions` kept as its summary.
pub const MAX_INSTRUCTIONS_CHARS: usize = 2_048;

/// `instructions` cut to [`MAX_INSTRUCTIONS_CHARS`], marked when cut.
fn bounded_instructions(instructions: &str) -> String {
    const MARKER: &str = " [truncated]";
    if instructions.chars().count() <= MAX_INSTRUCTIONS_CHARS {
        return instructions.to_owned();
    }
    let mut cut = instructions
        .chars()
        .take(MAX_INSTRUCTIONS_CHARS - MARKER.len())
        .collect::<String>();
    cut.push_str(MARKER);
    cut
}

#[derive(Clone)]
struct CachedTool {
    raw_name: String,
    spec: ToolSpec,
}

type ClientService = RunningService<RoleClient, McpClientHandler>;

struct ServerRuntime {
    name: String,
    sanitized_name: String,
    loaded: LoadedMcpServer,
    status: Mutex<McpServerStatus>,
    tools: Mutex<Vec<CachedTool>>,
    /// How many tools of the last listing the filters left out.
    filtered_tools: AtomicUsize,
    /// The last listing, as [`McpServerStatus::server_tools`].
    server_tools: Mutex<Vec<cookie_agent_protocol::McpServerTool>>,
    /// As [`McpServerStatus::instructions`].
    instructions: Mutex<Option<String>>,
    list_generation: AtomicU64,
    publication: Mutex<()>,
    tool_refresh: Mutex<ToolRefreshDebounce>,
    connect_lock: AsyncMutex<()>,
    service: AsyncMutex<Option<ClientService>>,
    superseded: CancellationToken,
    registry: Weak<RegistryInner>,
    /// OAuth state of a remote server.
    #[cfg(feature = "oauth")]
    auth: oauth::ServerAuth,
    /// The installed connection, watched for drops.
    connection: Mutex<Option<LiveConnection>>,
}

/// Identifies the installed connection and retires its drop watcher when it
/// is closed on purpose.
struct LiveConnection {
    id: u64,
    retired: CancellationToken,
}

impl Drop for LiveConnection {
    fn drop(&mut self) {
        self.retired.cancel();
    }
}

/// A transport that signals `lost` when its peer stops sending: a stdio
/// process exit, a closed pipe, or an HTTP session the transport gave up on.
struct WatchedTransport<T> {
    inner: T,
    lost: CancellationToken,
    progress: Arc<ConnectionProgress>,
}

impl<T> WatchedTransport<T> {
    fn new(inner: T, lost: &CancellationToken) -> Self {
        Self {
            inner,
            lost: lost.clone(),
            progress: Arc::default(),
        }
    }
}

impl<T: Transport<RoleClient>> Transport<RoleClient> for WatchedTransport<T> {
    type Error = T::Error;

    fn send(
        &mut self,
        item: TxJsonRpcMessage<RoleClient>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        self.progress.sending(&item);
        self.inner.send(item)
    }

    fn receive(&mut self) -> impl Future<Output = Option<RxJsonRpcMessage<RoleClient>>> + Send {
        let lost = &self.lost;
        let progress = &self.progress;
        let receive = self.inner.receive();
        async move {
            let message = receive.await;
            if let Some(message) = &message {
                progress.received(message);
            } else {
                lost.cancel();
            }
            message
        }
    }

    fn close(&mut self) -> impl Future<Output = Result<(), Self::Error>> + Send {
        self.inner.close()
    }
}

struct ToolRefreshDebounce {
    peer: Option<Peer<RoleClient>>,
    cancellation: CancellationToken,
    notify: Arc<Notify>,
    worker: Option<tokio::task::JoinHandle<()>>,
    #[cfg(test)]
    armed: Arc<AtomicU64>,
}

impl Default for ToolRefreshDebounce {
    fn default() -> Self {
        Self {
            peer: None,
            cancellation: CancellationToken::new(),
            notify: Arc::new(Notify::new()),
            worker: None,
            #[cfg(test)]
            armed: Arc::new(AtomicU64::new(0)),
        }
    }
}

impl ToolRefreshDebounce {
    fn cancel(&mut self) {
        self.peer = None;
        self.cancellation.cancel();
        if let Some(worker) = self.worker.take() {
            worker.abort();
        }
    }
}

impl Drop for ServerRuntime {
    fn drop(&mut self) {
        self.tool_refresh
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .cancel();
    }
}

struct RegistryInner {
    servers: Mutex<BTreeMap<String, Arc<ServerRuntime>>>,
    reserved_names: Mutex<HashSet<String>>,
    claimed_names: Mutex<HashMap<String, String>>,
    /// The daemon's OAuth credential store; without one no server uses
    /// OAuth.
    #[cfg(feature = "oauth")]
    oauth_credentials: Option<oauth::OAuthCredentialFile>,
    /// Told about every change and failure, besides the subscribers.
    observer: Option<Arc<dyn McpObserver>>,
    shutdown: CancellationToken,
    connection_tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    active_connects: AtomicUsize,
    connects_idle: Notify,
    eager_pending: AtomicUsize,
    eager_ready: Notify,
    /// Bumped on every server configuration or status change.
    changes: tokio::sync::watch::Sender<u64>,
    /// Connection failures, for clients viewing affected sessions.
    failures: tokio::sync::broadcast::Sender<McpServerFailure>,
    /// How a dropped connection is re-established.
    reconnect: Mutex<ReconnectPolicy>,
    /// Source of [`LiveConnection::id`].
    connection_ids: AtomicU64,
    /// [`McpRegistryOptions::working_dir`].
    working_dir: Option<std::path::PathBuf>,
}

impl RegistryInner {
    fn changed(&self) {
        self.changes
            .send_modify(|revision| *revision = revision.wrapping_add(1));
        if let Some(observer) = &self.observer {
            observer.changed();
        }
    }

    fn failed(&self, failure: McpServerFailure) {
        if let Some(observer) = &self.observer {
            observer.failed(&failure);
        }
        let _ = self.failures.send(failure);
    }
}

/// Learns about a registry's changes as they happen, synchronously, such as
/// the daemon merging the servers of every runtime into one stream.
pub trait McpObserver: Send + Sync {
    /// A server's configuration or status changed.
    fn changed(&self);
    /// A server failed to connect, or dropped and did not reconnect.
    fn failed(&self, failure: &McpServerFailure);
}

/// How [`McpRegistry::new`] opens a registry.
#[derive(Default)]
pub struct McpRegistryOptions {
    /// The OAuth credential store (`mcp-oauth.json`). Without one, remote
    /// servers connect without OAuth.
    #[cfg(feature = "oauth")]
    pub oauth_store: Option<std::path::PathBuf>,
    pub observer: Option<Arc<dyn McpObserver>>,
    /// Where a stdio server runs when its configuration names no `cwd`,
    /// and what a relative `cwd` resolves against: the hosting instance's
    /// workspace, or a home directory. Without one, a server with no `cwd`
    /// inherits this process's working directory.
    pub working_dir: Option<std::path::PathBuf>,
}

#[derive(Clone)]
pub struct McpRegistry {
    inner: Arc<RegistryInner>,
}

impl std::fmt::Debug for McpRegistry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("McpRegistry")
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
struct McpClientHandler {
    server: Weak<ServerRuntime>,
    lost: CancellationToken,
}

/// The protocol version of the legacy `initialize` handshake.
const LEGACY_PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion::V_2025_11_25;

/// Whether a failed `server/discover` probe means the server refused its
/// protocol version, however it phrased the refusal: a dedicated code, or a
/// generic one whose message names the protocol version.
fn refuses_protocol_version(error: &rmcp::service::ClientInitializeError) -> bool {
    let rmcp::service::ClientInitializeError::JsonRpcError(error) = error else {
        return false;
    };
    error.code == ErrorCode::UNSUPPORTED_PROTOCOL_VERSION
        || error
            .message
            .to_ascii_lowercase()
            .contains("protocol version")
}

struct ActiveConnect(Arc<RegistryInner>);

impl ActiveConnect {
    fn new(registry: Arc<RegistryInner>) -> Self {
        registry.active_connects.fetch_add(1, Ordering::AcqRel);
        Self(registry)
    }
}

impl Drop for ActiveConnect {
    fn drop(&mut self) {
        if self.0.active_connects.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.connects_idle.notify_waiters();
        }
    }
}

struct EagerConnect(Arc<RegistryInner>);

impl Drop for EagerConnect {
    fn drop(&mut self) {
        if self.0.eager_pending.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.eager_ready.notify_waiters();
        }
    }
}

#[derive(Clone)]
struct ChildCleanup(Arc<ChildCleanupInner>);

struct ChildCleanupInner {
    done: AtomicBool,
    notify: Notify,
}

impl ChildCleanup {
    fn new() -> Self {
        Self(Arc::new(ChildCleanupInner {
            done: AtomicBool::new(false),
            notify: Notify::new(),
        }))
    }

    fn finish(&self) {
        self.0.done.store(true, Ordering::Release);
        self.0.notify.notify_waiters();
    }

    async fn wait(&self) {
        while !self.0.done.load(Ordering::Acquire) {
            let notified = self.0.notify.notified();
            if self.0.done.load(Ordering::Acquire) {
                break;
            }
            notified.await;
        }
    }
}

struct ReapingChildTransport {
    inner: Option<TokioChildProcess>,
    cleanup: ChildCleanup,
    /// The record of the server's systemd scope, which goes once the
    /// process is shut down.
    scope: Option<cookie_agent_runtime_api::process_scope::ScopeRecord>,
    /// The server's process group, which it leads.
    process_group: Option<u32>,
}

impl ReapingChildTransport {
    fn new(
        inner: TokioChildProcess,
        cleanup: ChildCleanup,
        scope: Option<cookie_agent_runtime_api::process_scope::ScopeRecord>,
        process_group: Option<u32>,
    ) -> Self {
        Self {
            inner: Some(inner),
            cleanup,
            scope,
            process_group,
        }
    }
}

/// Once the server is shut down, or ended by itself, stops what it left in
/// its process group (`SIGTERM`, then `SIGKILL`), keeping the scope record
/// until then. Processes it detached with `setsid` keep running.
fn stop_leftovers(
    process_group: Option<u32>,
    scope: Option<cookie_agent_runtime_api::process_scope::ScopeRecord>,
) {
    #[cfg(unix)]
    if let Some(group) = process_group {
        cookie_agent_runtime_api::process_scope::stop_process_group(group, scope);
        return;
    }
    let _ = process_group;
    drop(scope);
}

impl Transport<RoleClient> for ReapingChildTransport {
    type Error = std::io::Error;

    fn send(
        &mut self,
        item: TxJsonRpcMessage<RoleClient>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        self.inner
            .as_mut()
            .expect("open child transport")
            .send(item)
    }

    fn receive(&mut self) -> impl Future<Output = Option<RxJsonRpcMessage<RoleClient>>> + Send {
        self.inner.as_mut().expect("open child transport").receive()
    }

    fn close(&mut self) -> impl Future<Output = Result<(), Self::Error>> + Send {
        let inner = self.inner.take();
        let cleanup = self.cleanup.clone();
        let scope = self.scope.take();
        let process_group = self.process_group;
        async move {
            let result = match inner {
                Some(mut inner) => inner.graceful_shutdown().await,
                None => Ok(()),
            };
            stop_leftovers(process_group, scope);
            cleanup.finish();
            result
        }
    }
}

impl Drop for ReapingChildTransport {
    fn drop(&mut self) {
        let Some(mut inner) = self.inner.take() else {
            return;
        };
        let cleanup = self.cleanup.clone();
        let scope = self.scope.take();
        let process_group = self.process_group;
        tokio::spawn(async move {
            let _ = inner.graceful_shutdown().await;
            stop_leftovers(process_group, scope);
            cleanup.finish();
        });
    }
}

impl ClientHandler for McpClientHandler {
    /// The legacy handshake's `initialize` names this version; the
    /// `server/discover` probe names its own.
    fn get_info(&self) -> rmcp::model::ClientInfo {
        let mut info = rmcp::model::ClientInfo::default();
        info.protocol_version = LEGACY_PROTOCOL_VERSION;
        info
    }

    fn create_message(
        &self,
        _params: CreateMessageRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> impl Future<Output = Result<CreateMessageResult, ErrorData>> + Send + '_ {
        std::future::ready(Err(unsupported_server_request("sampling/createMessage")))
    }

    fn list_roots(
        &self,
        _context: RequestContext<RoleClient>,
    ) -> impl Future<Output = Result<ListRootsResult, ErrorData>> + Send + '_ {
        std::future::ready(Err(unsupported_server_request("roots/list")))
    }

    fn create_elicitation(
        &self,
        _request: ElicitRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> impl Future<Output = Result<ElicitResult, ErrorData>> + Send + '_ {
        std::future::ready(Err(unsupported_server_request("elicitation/create")))
    }

    async fn on_tool_list_changed(&self, context: NotificationContext<RoleClient>) {
        let Some(server) = self.server.upgrade() else {
            return;
        };
        server.schedule_tool_refresh(context.peer);
    }
}

fn unsupported_server_request(method: &str) -> ErrorData {
    ErrorData::new(
        ErrorCode::METHOD_NOT_FOUND,
        format!("unsupported MCP server request `{method}`"),
        None,
    )
}

/// A stdio server's working directory: `cwd` when absolute, `cwd` under
/// `base` when relative, else `base`.
fn resolve_working_dir(
    cwd: Option<&str>,
    base: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    match (cwd.map(std::path::Path::new), base) {
        (Some(cwd), Some(base)) if cwd.is_relative() => Some(base.join(cwd)),
        (Some(cwd), _) => Some(cwd.to_owned()),
        (None, base) => base.map(std::path::Path::to_owned),
    }
}

impl McpRegistry {
    /// A registry for `servers`; [`Self::start_eager`] connects them.
    /// Server names must stay distinct after sanitization.
    pub fn new(
        servers: BTreeMap<String, LoadedMcpServer>,
        options: McpRegistryOptions,
    ) -> Result<Self, ToolError> {
        #[cfg(feature = "oauth")]
        let oauth_credentials = options
            .oauth_store
            .map(oauth::OAuthCredentialFile::open)
            .transpose()?;
        let inner = Arc::new(RegistryInner {
            servers: Mutex::new(BTreeMap::new()),
            // Names of the hosting runtime's other tools; collisions with
            // other runtimes and the base layer are resolved by prefixing.
            reserved_names: Mutex::new(HashSet::new()),
            claimed_names: Mutex::new(HashMap::new()),
            #[cfg(feature = "oauth")]
            oauth_credentials,
            observer: options.observer,
            shutdown: CancellationToken::new(),
            connection_tasks: Mutex::new(Vec::new()),
            active_connects: AtomicUsize::new(0),
            connects_idle: Notify::new(),
            eager_pending: AtomicUsize::new(0),
            eager_ready: Notify::new(),
            changes: tokio::sync::watch::channel(0).0,
            failures: tokio::sync::broadcast::channel(64).0,
            reconnect: Mutex::new(ReconnectPolicy::default()),
            connection_ids: AtomicU64::new(1),
            working_dir: options.working_dir,
        });
        let mut sanitized_servers = HashMap::new();
        let mut runtimes = BTreeMap::new();
        for (name, loaded) in servers {
            let sanitized_name = sanitize_name(&name);
            if let Some(existing) = sanitized_servers.insert(sanitized_name.clone(), name.clone()) {
                return Err(ToolError::execution(format!(
                    "MCP server `{name}` collides with server `{existing}` after name sanitization"
                )));
            }
            let state = if loaded.config.enabled {
                McpServerState::Disconnected
            } else {
                McpServerState::Disabled
            };
            let runtime =
                ServerRuntime::new(name.clone(), sanitized_name, loaded, state, None, &inner);
            runtimes.insert(name, runtime);
        }
        *inner.servers.lock().unwrap_or_else(|p| p.into_inner()) = runtimes;
        Ok(Self { inner })
    }

    /// Reserves the names of `provider`'s tools, the hosting runtime's
    /// other tools: an MCP server that generates one of them fails.
    pub fn reserve_provider(&self, provider: &dyn ToolProvider) -> Result<(), ToolError> {
        let Ok(tools) = provider.tools_for_session(&SessionToolContext::new(
            cookie_agent_protocol::SessionId::new_v7(),
        )) else {
            // Session-dependent providers are checked when they publish tools.
            return Ok(());
        };
        let mut reserved = self
            .inner
            .reserved_names
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let claimed = self
            .inner
            .claimed_names
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        for tool in tools {
            if let Some(server) = claimed.get(&tool.name) {
                return Err(ToolError::execution(format!(
                    "MCP server `{server}` generated tool name `{}` which collides with a registered tool",
                    tool.name
                )));
            }
            reserved.insert(tool.name);
        }
        Ok(())
    }

    /// Connects every enabled server that has not connected yet, on
    /// `runtime`. [`Self::await_eager_ready`] waits for these attempts.
    pub fn start_eager(&self, runtime: &tokio::runtime::Handle) {
        let servers = self
            .servers()
            .into_iter()
            .filter(|server| {
                server.loaded.config.enabled
                    && server.current_state() == McpServerState::Disconnected
            })
            .collect::<Vec<_>>();
        self.inner
            .eager_pending
            .fetch_add(servers.len(), Ordering::AcqRel);
        for server in servers {
            // Visible at once, so a status read before the task runs shows
            // the attempt.
            server.set_status(McpServerState::Connecting, None);
            let registry = Arc::clone(&self.inner);
            let task_registry = Arc::clone(&registry);
            let eager = EagerConnect(Arc::clone(&task_registry));
            let task = runtime.spawn(async move {
                let _eager = eager;
                if let Err(error) = server.connect().await
                    && !task_registry.shutdown.is_cancelled()
                {
                    server.fail(error.message());
                }
            });
            keep_connection_task(
                &mut registry
                    .connection_tasks
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()),
                task,
            );
        }
    }

    /// Connects the enabled servers of `wanted` that are not connected (not
    /// started, or stopped), as startup connections that the next run waits
    /// for, and stops the connected ones `wanted` leaves out, on `runtime`
    /// (`docs/site/specs/session-tool-groups.md` section 10). A server that
    /// failed is stopped when unwanted and otherwise left to
    /// [`Self::retry_failed`]; one waiting for OAuth is left as it is.
    pub fn set_wanted(
        &self,
        wanted: &std::collections::BTreeSet<String>,
        runtime: &tokio::runtime::Handle,
    ) {
        for server in self.servers() {
            if !server.loaded.config.enabled {
                continue;
            }
            let state = server.current_state();
            if wanted.contains(&server.name) {
                if matches!(
                    state,
                    McpServerState::Disconnected | McpServerState::Stopped
                ) {
                    server.set_status(McpServerState::Connecting, None);
                    self.inner.eager_pending.fetch_add(1, Ordering::AcqRel);
                    let readiness = EagerConnect(Arc::clone(&self.inner));
                    let _ = self.spawn_connection(server, runtime, Some(readiness));
                }
            } else if matches!(
                state,
                McpServerState::Connected | McpServerState::Reconnecting | McpServerState::Failed
            ) {
                runtime.spawn(async move { server.stop().await });
            }
        }
    }

    /// Retries every enabled server whose last connection attempt failed, as
    /// when a session that uses them is created or opened. The retries count
    /// as startup connections: the next run waits for them to finish.
    pub fn retry_failed(&self, runtime: &tokio::runtime::Handle) {
        for server in self.servers() {
            if !server.loaded.config.enabled || server.current_state() != McpServerState::Failed {
                continue;
            }
            // Visible at once, so a client that looks right after the
            // session opened sees the attempt rather than the old failure.
            server.set_status(McpServerState::Connecting, None);
            self.inner.eager_pending.fetch_add(1, Ordering::AcqRel);
            let readiness = EagerConnect(Arc::clone(&self.inner));
            let _ = self.spawn_connection(server, runtime, Some(readiness));
        }
    }

    /// Connection failures as they happen.
    #[must_use]
    pub fn subscribe_failures(&self) -> tokio::sync::broadcast::Receiver<McpServerFailure> {
        self.inner.failures.subscribe()
    }

    /// Replaces how dropped connections are re-established, for tests that
    /// cannot wait for the production backoff.
    pub fn set_reconnect_policy(&self, policy: ReconnectPolicy) {
        *self
            .inner
            .reconnect
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = policy;
    }

    /// Waits until every connection attempt [`Self::start_eager`] and
    /// [`Self::retry_failed`] started has finished, successfully or not.
    pub async fn await_eager_ready(&self) {
        while self.inner.eager_pending.load(Ordering::Acquire) != 0 {
            let notified = self.inner.eager_ready.notified();
            if self.inner.eager_pending.load(Ordering::Acquire) == 0 {
                break;
            }
            notified.await;
        }
    }

    /// Stops every server and waits for connection attempts to end.
    pub async fn shutdown(&self) {
        self.inner.shutdown.cancel();
        for server in self.servers() {
            server.cancel_tool_refresh();
        }
        let tasks = self
            .inner
            .connection_tasks
            .lock()
            .map(|mut tasks| tasks.drain(..).collect::<Vec<_>>())
            .unwrap_or_default();
        for mut task in tasks {
            if tokio::time::timeout(Duration::from_secs(5), &mut task)
                .await
                .is_err()
            {
                task.abort();
                let _ = task.await;
            }
        }
        for server in self.servers() {
            let mut service = server.service.lock().await;
            if let Some(service) = service.as_mut() {
                let _ = service.close_with_timeout(Duration::from_secs(4)).await;
            }
            *service = None;
        }
        while self.inner.active_connects.load(Ordering::Acquire) != 0 {
            let notified = self.inner.connects_idle.notified();
            if self.inner.active_connects.load(Ordering::Acquire) == 0 {
                break;
            }
            notified.await;
        }
    }

    /// A counter bumped on every server configuration or status change.
    #[must_use]
    pub fn subscribe_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.inner.changes.subscribe()
    }

    /// The status of every server, by name.
    #[must_use]
    pub fn statuses(&self) -> Vec<McpServerStatus> {
        self.servers()
            .into_iter()
            .map(|server| {
                server
                    .status
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone()
            })
            .collect()
    }

    /// Adds `name`, or replaces its definition, and connects it when it is
    /// enabled.
    pub async fn upsert_server(
        &self,
        name: String,
        loaded: LoadedMcpServer,
    ) -> Result<(), ToolError> {
        let sanitized_name = sanitize_name(&name);
        let previous = {
            let servers = self
                .inner
                .servers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(existing) = servers
                .values()
                .find(|server| server.name != name && server.sanitized_name == sanitized_name)
            {
                return Err(ToolError::execution(format!(
                    "MCP server `{name}` collides with server `{}` after name sanitization",
                    existing.name
                )));
            }
            servers.get(&name).cloned()
        };
        #[cfg(feature = "oauth")]
        let (previous_auth, needs_auth_after_edit) = self
            .replace_credentials(previous.as_ref(), &name, &loaded)
            .await?;
        #[cfg(not(feature = "oauth"))]
        let needs_auth_after_edit = {
            if let Some(previous) = &previous {
                previous.supersede();
            }
            false
        };
        let state = if !loaded.config.enabled {
            McpServerState::Disabled
        } else if needs_auth_after_edit {
            McpServerState::NeedsAuth
        } else {
            McpServerState::Disconnected
        };
        let message = (state == McpServerState::NeedsAuth).then(|| {
            "OAuth credentials invalidated by MCP server configuration change; authenticate to connect".into()
        });
        let runtime = ServerRuntime::new(
            name.clone(),
            sanitized_name,
            loaded,
            state,
            message,
            &self.inner,
        );
        {
            let mut servers = self
                .inner
                .servers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            servers.insert(name, Arc::clone(&runtime));
        }
        #[cfg(feature = "oauth")]
        drop(previous_auth);
        if let Some(previous) = previous
            && let Some(mut service) = previous.service.lock().await.take()
        {
            let _ = service.close_with_timeout(Duration::from_secs(4)).await;
        }
        if runtime.loaded.config.enabled && runtime.current_state() == McpServerState::Disconnected
        {
            let handle = tokio::runtime::Handle::try_current()
                .map_err(|_| ToolError::execution("MCP runtime is unavailable"))?;
            self.spawn_connection(runtime, &handle, None)?;
        }
        self.inner.changed();
        Ok(())
    }

    /// Removes `name`, closing its connection (and forgetting its OAuth
    /// credential).
    pub async fn remove_server(&self, name: &str) -> Result<(), ToolError> {
        let server = self.server(name)?;
        #[cfg(feature = "oauth")]
        let _auth = self.forget_credentials(&server).await?;
        server.supersede();
        let removed = {
            let mut servers = self
                .inner
                .servers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let removed = servers
                .get(name)
                .cloned()
                .ok_or_else(|| ToolError::execution(format!("unknown MCP server `{name}`")))?;
            servers.remove(name);
            removed
        };
        if let Some(mut service) = removed.service.lock().await.take() {
            let _ = service.close_with_timeout(Duration::from_secs(4)).await;
        }
        #[cfg(feature = "oauth")]
        removed.end_auth_flow();
        self.inner.changed();
        Ok(())
    }

    /// Closes `name`'s connection and connects it again now, waiting for
    /// the attempt.
    pub async fn reconnect_server(&self, name: &str) -> Result<(), ToolError> {
        let server = self.server(name)?;
        // In the daemon the same gate already excludes removal and replacement
        // of this server. Do not serialize startup with edits of other servers.
        #[cfg(feature = "oauth")]
        let _mutation = server.auth.lock.lock().await;
        if server.superseded.is_cancelled() {
            return Err(server.superseded_error());
        }
        if !server.loaded.config.enabled {
            return Err(ToolError::execution(format!(
                "MCP server `{name}` is disabled"
            )));
        }
        server.cancel_tool_refresh();
        server.retire_connection();
        server.clear_claims();
        server
            .tools
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        if let Some(mut service) = server.service.lock().await.take() {
            let _ = service.close_with_timeout(Duration::from_secs(4)).await;
        }
        server.set_status(McpServerState::Disconnected, None);
        match server.connect().await {
            Ok(()) => Ok(()),
            Err(error) => {
                server.fail(error.message());
                Err(error)
            }
        }
    }

    fn spawn_connection(
        &self,
        server: Arc<ServerRuntime>,
        runtime: &tokio::runtime::Handle,
        readiness: Option<EagerConnect>,
    ) -> Result<(), ToolError> {
        let registry = Arc::clone(&self.inner);
        let mut tasks = registry
            .connection_tasks
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if registry.shutdown.is_cancelled() {
            return Err(ToolError::execution("MCP registry is shutting down"));
        }
        let task_registry = Arc::clone(&registry);
        let task = runtime.spawn(async move {
            let _readiness = readiness;
            if let Err(error) = server.connect().await
                && !task_registry.shutdown.is_cancelled()
            {
                server.fail(error.message());
            }
        });
        keep_connection_task(&mut tasks, task);
        Ok(())
    }

    /// The server that publishes the tool `generated`.
    fn publisher(&self, generated: &str) -> Option<Arc<ServerRuntime>> {
        self.servers()
            .into_iter()
            .find(|server| server.publishes(generated))
    }

    fn servers(&self) -> Vec<Arc<ServerRuntime>> {
        self.inner
            .servers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .cloned()
            .collect()
    }

    fn server(&self, name: &str) -> Result<Arc<ServerRuntime>, ToolError> {
        self.inner
            .servers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(name)
            .cloned()
            .ok_or_else(|| ToolError::execution(format!("unknown MCP server `{name}`")))
    }

    fn resolve_tool(&self, tool_name: &str) -> Result<(Arc<ServerRuntime>, String), ToolError> {
        for server in self.servers() {
            if let Some(raw) = server.raw_tool_name(tool_name) {
                return Ok((server, raw));
            }
        }
        Err(ToolError::execution(format!(
            "unknown MCP tool `{tool_name}`"
        )))
    }
}

impl ServerRuntime {
    fn new(
        name: String,
        sanitized_name: String,
        loaded: LoadedMcpServer,
        state: McpServerState,
        message: Option<String>,
        registry: &Arc<RegistryInner>,
    ) -> Arc<Self> {
        Arc::new(Self {
            status: Mutex::new(McpServerStatus {
                server: name.clone(),
                state,
                message,
                tools: Vec::new(),
                filtered_tools: 0,
                server_tools: Vec::new(),
                auth_in_progress: false,
                instructions: None,
            }),
            name,
            sanitized_name,
            loaded,
            tools: Mutex::new(Vec::new()),
            filtered_tools: AtomicUsize::new(0),
            server_tools: Mutex::new(Vec::new()),
            instructions: Mutex::new(None),
            list_generation: AtomicU64::new(0),
            publication: Mutex::new(()),
            tool_refresh: Mutex::new(ToolRefreshDebounce::default()),
            connect_lock: AsyncMutex::new(()),
            service: AsyncMutex::new(None),
            superseded: CancellationToken::new(),
            registry: Arc::downgrade(registry),
            #[cfg(feature = "oauth")]
            auth: oauth::ServerAuth::default(),
            connection: Mutex::new(None),
        })
    }

    /// Whether the server authenticates with OAuth: a remote server whose
    /// OAuth is not disabled or overridden by a static `Authorization`
    /// header, in a registry with a credential store.
    #[cfg(feature = "oauth")]
    fn oauth_enabled(&self) -> bool {
        self.registry
            .upgrade()
            .is_some_and(|registry| registry.oauth_credentials.is_some())
            && oauth::oauth_enabled_config(&self.loaded.config)
    }

    /// Marks the server `needs_auth` when `error` is an OAuth authorization
    /// failure of an OAuth server, and returns the error to report then.
    fn service_auth_failure(&self, error: &rmcp::service::ServiceError) -> Option<ToolError> {
        #[cfg(feature = "oauth")]
        if self.oauth_enabled() && oauth::service_error_requires_auth(error) {
            self.mark_needs_auth(oauth::auth_challenge(error), error);
            return Some(self.needs_auth_error());
        }
        let _ = error;
        None
    }

    /// [`Self::service_auth_failure`] for a failed MCP initialization.
    fn initialize_auth_failure(
        &self,
        error: &rmcp::service::ClientInitializeError,
    ) -> Option<ToolError> {
        #[cfg(feature = "oauth")]
        if self.oauth_enabled() && oauth::initialize_error_requires_auth(error) {
            self.mark_needs_auth(error.auth_challenge().map(str::to_owned), error);
            return Some(self.needs_auth_error());
        }
        let _ = error;
        None
    }

    #[cfg(feature = "oauth")]
    fn needs_auth_error(&self) -> ToolError {
        ToolError::execution(format!(
            "MCP server `{}` requires OAuth authorization",
            self.name
        ))
    }

    /// Where the server's process starts: its configured `cwd`, resolved
    /// against the registry's working directory when relative, else that
    /// working directory; `None` inherits this process's.
    fn working_dir(&self) -> Option<std::path::PathBuf> {
        let base = self
            .registry
            .upgrade()
            .and_then(|registry| registry.working_dir.clone());
        resolve_working_dir(self.loaded.config.cwd.as_deref(), base.as_deref())
    }

    fn timeout(&self) -> Duration {
        Duration::from_millis(self.loaded.config.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS))
    }

    fn current_state(&self) -> McpServerState {
        self.status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .state
            .clone()
    }

    fn set_status(&self, state: McpServerState, message: Option<String>) {
        {
            let mut status = self.status.lock().unwrap_or_else(|p| p.into_inner());
            status.state = state;
            status.message = message;
            status.tools = self
                .tools
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .iter()
                .map(|tool| tool.spec.name.clone())
                .collect();
            status.filtered_tools = self.filtered_tools.load(Ordering::Acquire);
            status.server_tools = self
                .server_tools
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            status.instructions = self
                .instructions
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
        }
        self.notify_changed();
    }

    fn notify_changed(&self) {
        if let Some(registry) = self.registry.upgrade() {
            registry.changed();
        }
    }

    fn fail(&self, message: String) {
        let message = cookie_agent_protocol::diagnostics::sanitize(&message, 4096);
        if self.superseded.is_cancelled() {
            return;
        }
        if self.current_state() == McpServerState::NeedsAuth {
            return;
        }
        self.clear_claims();
        self.tools.lock().unwrap_or_else(|p| p.into_inner()).clear();
        self.filtered_tools.store(0, Ordering::Release);
        self.server_tools
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        self.set_status(McpServerState::Failed, Some(message.clone()));
        if let Some(registry) = self.registry.upgrade() {
            registry.failed(McpServerFailure {
                server: self.name.clone(),
                reason: message,
            });
        }
    }

    /// Forgets the installed connection without treating its end as a drop.
    fn retire_connection(&self) {
        self.connection
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
    }

    /// Installs `lost` as the current connection's drop signal and spawns
    /// the task that reconnects when it fires.
    fn watch_connection(self: &Arc<Self>, registry: &Arc<RegistryInner>, lost: CancellationToken) {
        let id = registry.connection_ids.fetch_add(1, Ordering::Relaxed);
        let retired = CancellationToken::new();
        *self
            .connection
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(LiveConnection {
            id,
            retired: retired.clone(),
        });
        let server = Arc::downgrade(self);
        let shutdown = registry.shutdown.clone();
        let superseded = self.superseded.clone();
        let task = tokio::spawn(async move {
            tokio::select! {
                () = lost.cancelled() => {}
                () = retired.cancelled() => return,
                () = shutdown.cancelled() => return,
                () = superseded.cancelled() => return,
            }
            if let Some(server) = server.upgrade() {
                server.recover(id).await;
            }
        });
        let mut tasks = registry
            .connection_tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        tasks.retain(|task| !task.is_finished());
        tasks.push(task);
    }

    /// Bridges the drop of connection `id`: the server's tools stay
    /// published while [`ReconnectPolicy`] re-establishes it, and are
    /// dropped when every attempt fails.
    async fn recover(self: Arc<Self>, id: u64) {
        let Some(registry) = self.registry.upgrade() else {
            return;
        };
        {
            let mut connection = self
                .connection
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if connection.as_ref().map(|connection| connection.id) != Some(id) {
                return;
            }
            *connection = None;
        }
        if registry.shutdown.is_cancelled() || self.superseded.is_cancelled() {
            return;
        }
        if let Some(mut dead) = self.service.lock().await.take() {
            let _ = dead.close_with_timeout(Duration::from_secs(1)).await;
        }
        self.cancel_tool_refresh_task();
        self.set_status(
            McpServerState::Reconnecting,
            Some("connection lost; reconnecting".into()),
        );
        let policy = registry
            .reconnect
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let outcome = tokio::select! {
            outcome = policy.run(&registry.shutdown, |attempt| {
                let server = Arc::clone(&self);
                async move {
                    // A manual reconnect, edit, or auth challenge took over.
                    if server.current_state() != McpServerState::Reconnecting {
                        return Ok(());
                    }
                    server.set_status(
                        McpServerState::Reconnecting,
                        Some(format!("connection lost; reconnect attempt {attempt}")),
                    );
                    server.connect().await.map_err(|error| error.message())
                }
            }) => outcome,
            () = self.superseded.cancelled() => ReconnectOutcome::Cancelled,
        };
        if let ReconnectOutcome::Exhausted {
            attempts,
            last_error,
        } = outcome
            && self.current_state() == McpServerState::Reconnecting
        {
            self.fail(format!(
                "MCP server `{}` disconnected and did not reconnect after {attempts} attempts: {last_error}",
                self.name
            ));
        }
    }

    /// Disconnects the server because no session wants it: its tools leave,
    /// its last listing stays in its status for the panels.
    async fn stop(&self) {
        self.cancel_tool_refresh();
        self.retire_connection();
        self.clear_claims();
        let listed = {
            let status = self.status.lock().unwrap_or_else(|p| p.into_inner());
            (
                status.tools.clone(),
                status.server_tools.clone(),
                status.filtered_tools,
            )
        };
        self.tools.lock().unwrap_or_else(|p| p.into_inner()).clear();
        if let Some(mut service) = self.service.lock().await.take() {
            let _ = service.close_with_timeout(Duration::from_secs(4)).await;
        }
        {
            let mut status = self.status.lock().unwrap_or_else(|p| p.into_inner());
            status.state = McpServerState::Stopped;
            status.message = Some("no session uses it".to_owned());
            (status.tools, status.server_tools, status.filtered_tools) = listed;
        }
        self.notify_changed();
    }

    fn supersede(&self) {
        self.superseded.cancel();
        self.cancel_tool_refresh_task();
        #[cfg(feature = "oauth")]
        self.end_auth_flow();
        self.next_list_generation();
        self.clear_claims();
    }

    fn clear_claims(&self) {
        if let Some(registry) = self.registry.upgrade() {
            registry
                .claimed_names
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .retain(|_, owner| owner != &self.name);
        }
    }

    /// Whether this server publishes the tool `generated`.
    fn publishes(&self, generated: &str) -> bool {
        self.tools
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|tool| tool.spec.name == generated)
    }

    fn raw_tool_name(&self, generated: &str) -> Option<String> {
        self.tools
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .find(|tool| tool.spec.name == generated)
            .map(|tool| tool.raw_name.clone())
    }

    async fn connect(self: &Arc<Self>) -> Result<(), ToolError> {
        let registry = self
            .registry
            .upgrade()
            .ok_or_else(|| ToolError::execution("MCP registry is unavailable"))?;
        if registry.shutdown.is_cancelled() {
            return Err(ToolError::execution("MCP registry is shutting down"));
        }
        if self.superseded.is_cancelled() {
            return Err(self.superseded_error());
        }
        let _active = ActiveConnect::new(Arc::clone(&registry));
        let _connect = tokio::select! {
            lock = self.connect_lock.lock() => lock,
            () = registry.shutdown.cancelled() => {
                return Err(ToolError::execution("MCP registry is shutting down"));
            }
            () = self.superseded.cancelled() => {
                return Err(self.superseded_error());
            }
        };
        if registry.shutdown.is_cancelled() {
            return Err(ToolError::execution("MCP registry is shutting down"));
        }
        if self.superseded.is_cancelled() {
            return Err(self.superseded_error());
        }
        match self.current_state() {
            McpServerState::Connected => return Ok(()),
            McpServerState::Disabled => {
                return Err(ToolError::execution(format!(
                    "MCP server `{}` is disabled",
                    self.name
                )));
            }
            McpServerState::NeedsAuth => {
                return Err(ToolError::execution(format!(
                    "MCP server `{}` requires OAuth authorization",
                    self.name
                )));
            }
            McpServerState::Disconnected
            | McpServerState::Stopped
            | McpServerState::Connecting
            | McpServerState::Reconnecting
            | McpServerState::Failed => {}
        }
        self.reset_tool_refresh();
        // A reconnect keeps its state, so the tools stay published.
        if self.current_state() != McpServerState::Reconnecting {
            self.set_status(McpServerState::Connecting, None);
        }
        let lost = CancellationToken::new();
        let handler = McpClientHandler {
            server: Arc::downgrade(self),
            lost: lost.clone(),
        };
        let lifecycle = ClientLifecycleMode::Auto {
            preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            legacy_version: Some(LEGACY_PROTOCOL_VERSION),
        };
        let timeout = self.timeout();
        let mut service = if let Some(command) = &self.loaded.config.command {
            // In a systemd scope of its own where scopes work, apart from
            // the runtime and the jobs agents run.
            let launch = cookie_agent_runtime_api::process_scope::launch(
                cookie_agent_runtime_api::process_scope::ScopeKind::Mcp,
                cookie_agent_protocol::paths::resolve_program(command, &self.loaded.config.env),
                &self.loaded.config.args,
            );
            let mut process = launch.command();
            // The server's own `env` applies over the user's shell
            // environment.
            let environment = cookie_agent_runtime_api::shell_environment::environment().await;
            cookie_agent_runtime_api::shell_environment::apply(
                environment.as_deref(),
                &mut process,
            );
            process.envs(&self.loaded.config.env);
            if let Some(cwd) = self.working_dir() {
                process.current_dir(cwd);
            }
            let spawn_failed = |error: std::io::Error| {
                ToolError::execution(format!(
                    "MCP server `{}` failed to spawn command `{command}`: {error}",
                    self.name,
                ))
            };
            launch.finish(&mut process).map_err(spawn_failed)?;
            let mut wrapped = CommandWrap::from(process);
            #[cfg(unix)]
            wrapped.wrap(ProcessGroup::leader());
            #[cfg(windows)]
            wrapped.wrap(JobObject);
            let transport = TokioChildProcess::new(wrapped).map_err(spawn_failed)?;
            let cleanup = ChildCleanup::new();
            let process_group = transport.id();
            let scope = launch
                .scope()
                .zip(process_group)
                .map(|(scope, pid)| scope.started(pid, format!("the MCP server {}", self.name)));
            let transport = WatchedTransport::new(
                ReapingChildTransport::new(transport, cleanup.clone(), scope, process_group),
                &lost,
            );
            let outcome = tokio::select! {
                result = tokio::time::timeout(timeout, handler.serve_with_lifecycle(transport, lifecycle)) => Some(result),
                () = registry.shutdown.cancelled() => None,
                () = self.superseded.cancelled() => None,
            };
            match outcome {
                Some(Ok(Ok(service))) => service,
                Some(Ok(Err(error))) => {
                    cleanup.wait().await;
                    return Err(ToolError::execution(format!(
                        "MCP server `{}` connect failed: {error}",
                        self.name
                    )));
                }
                Some(Err(_)) => {
                    cleanup.wait().await;
                    return Err(ToolError::execution(format!(
                        "MCP server `{}` connect timed out",
                        self.name
                    )));
                }
                None => {
                    cleanup.wait().await;
                    return if self.superseded.is_cancelled() {
                        Err(self.superseded_error())
                    } else {
                        Err(ToolError::execution("MCP registry is shutting down"))
                    };
                }
            }
        } else {
            let url = self
                .loaded
                .config
                .url
                .as_ref()
                .expect("validated MCP transport");
            let mut headers = HashMap::new();
            for (name, value) in &self.loaded.config.headers {
                headers.insert(
                    http::HeaderName::try_from(name)
                        .map_err(|error| ToolError::execution(error.to_string()))?,
                    http::HeaderValue::try_from(value)
                        .map_err(|error| ToolError::execution(error.to_string()))?,
                );
            }
            let config = rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig::with_uri(url.clone())
                .custom_headers(headers);
            macro_rules! serve {
                ($transport:expr, $lifecycle:expr) => {
                    tokio::select! {
                        result = tokio::time::timeout(timeout, handler.clone().serve_with_lifecycle($transport, $lifecycle)) => result,
                        () = registry.shutdown.cancelled() => {
                            return Err(ToolError::execution("MCP registry is shutting down"));
                        }
                        () = self.superseded.cancelled() => {
                            return Err(self.superseded_error());
                        }
                    }
                };
            }
            macro_rules! serve_http {
                ($lifecycle:expr) => {{
                    #[cfg(feature = "oauth")]
                    let result = if self.oauth_enabled() {
                        serve!(
                            WatchedTransport::new(
                                self.oauth_transport(config.clone()).await?,
                                &lost
                            ),
                            $lifecycle
                        )
                    } else {
                        serve!(
                            WatchedTransport::new(
                                StreamableHttpClientTransport::from_config(config.clone()),
                                &lost,
                            ),
                            $lifecycle
                        )
                    };
                    #[cfg(not(feature = "oauth"))]
                    let result = serve!(
                        WatchedTransport::new(
                            StreamableHttpClientTransport::from_config(config.clone()),
                            &lost,
                        ),
                        $lifecycle
                    );
                    result
                }};
            }
            let mut result = serve_http!(lifecycle);
            // A server that predates `server/discover` may refuse the probe's
            // protocol version outright (HTTP 400, as the TypeScript SDK
            // does) rather than answer "method not found", the only refusal
            // rmcp falls back on. Such a server gets the legacy handshake.
            if matches!(&result, Ok(Err(error)) if refuses_protocol_version(error)) {
                result = serve_http!(ClientLifecycleMode::Initialize);
            }
            match result {
                Err(_) => {
                    return Err(ToolError::execution(format!(
                        "MCP server `{}` connect timed out",
                        self.name
                    )));
                }
                Ok(Err(error)) => {
                    if let Some(error) = self.initialize_auth_failure(&error) {
                        return Err(error);
                    }
                    return Err(ToolError::execution(format!(
                        "MCP server `{}` connect failed: {error}",
                        self.name
                    )));
                }
                Ok(Ok(service)) => service,
            }
        };
        // The server's instructions are its summary; each connection
        // refreshes them.
        *self.instructions.lock().unwrap_or_else(|p| p.into_inner()) = self
            .loaded
            .config
            .instructions
            .then(|| service.peer().peer_info())
            .flatten()
            .and_then(|info| info.instructions.as_deref().map(bounded_instructions))
            .filter(|instructions| !instructions.trim().is_empty());
        let generation = self.next_list_generation();
        let tools = tokio::select! {
            result = tokio::time::timeout(timeout, service.peer().list_all_tools()) => result,
            () = registry.shutdown.cancelled() => {
                let _ = service.close_with_timeout(Duration::from_secs(4)).await;
                return Err(ToolError::execution("MCP registry is shutting down"));
            }
            () = self.superseded.cancelled() => {
                let _ = service.close_with_timeout(Duration::from_secs(4)).await;
                return Err(self.superseded_error());
            }
        }
        .map_err(|_| {
            ToolError::execution(format!("MCP server `{}` tools/list timed out", self.name))
        })?;
        let tools = match tools {
            Ok(tools) => tools,
            Err(error) => {
                if let Some(error) = self.service_auth_failure(&error) {
                    let _ = service.close_with_timeout(Duration::from_secs(4)).await;
                    return Err(error);
                }
                return Err(ToolError::execution(format!(
                    "MCP server `{}` tools/list failed: {error}",
                    self.name
                )));
            }
        };
        self.publish_tools(generation, tools);
        if self.current_state() == McpServerState::Failed {
            return Err(ToolError::execution(
                self.status
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .message
                    .clone()
                    .unwrap_or_default(),
            ));
        }
        let mut installed = self.service.lock().await;
        if registry.shutdown.is_cancelled() || self.superseded.is_cancelled() {
            drop(installed);
            let _ = service.close_with_timeout(Duration::from_secs(4)).await;
            return if self.superseded.is_cancelled() {
                Err(self.superseded_error())
            } else {
                Err(ToolError::execution("MCP registry is shutting down"))
            };
        }
        *installed = Some(service);
        drop(installed);
        self.watch_connection(&registry, lost);
        self.set_status(McpServerState::Connected, None);
        Ok(())
    }

    fn next_list_generation(&self) -> u64 {
        let _publication = self.publication.lock().unwrap_or_else(|p| p.into_inner());
        self.list_generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn schedule_tool_refresh(self: &Arc<Self>, peer: Peer<RoleClient>) {
        let Some(registry) = self.registry.upgrade() else {
            return;
        };
        let mut refresh = self
            .tool_refresh
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if refresh.cancellation.is_cancelled() {
            return;
        }
        refresh.peer = Some(peer);
        if refresh.worker.is_none() {
            let server = Arc::downgrade(self);
            let notify = Arc::clone(&refresh.notify);
            let cancellation = refresh.cancellation.clone();
            let shutdown = registry.shutdown.clone();
            let superseded = self.superseded.clone();
            #[cfg(test)]
            let armed = Arc::clone(&refresh.armed);
            refresh.worker = Some(tokio::spawn(async move {
                loop {
                    tokio::select! {
                        () = notify.notified() => {}
                        () = cancellation.cancelled() => return,
                        () = shutdown.cancelled() => return,
                        () = superseded.cancelled() => return,
                    }
                    loop {
                        #[cfg(test)]
                        armed.fetch_add(1, Ordering::Release);
                        tokio::select! {
                            () = tokio::time::sleep(TOOL_LIST_DEBOUNCE) => break,
                            () = notify.notified() => {}
                            () = cancellation.cancelled() => return,
                            () = shutdown.cancelled() => return,
                            () = superseded.cancelled() => return,
                        }
                    }

                    let Some(server) = server.upgrade() else {
                        return;
                    };
                    if cancellation.is_cancelled() {
                        return;
                    }
                    let peer = {
                        let refresh = server
                            .tool_refresh
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if !Arc::ptr_eq(&refresh.notify, &notify) {
                            return;
                        }
                        refresh.peer.clone()
                    };
                    if let Some(peer) = peer
                        && !peer.is_transport_closed()
                    {
                        server.refresh_tools(peer, &cancellation, &shutdown).await;
                    }
                }
            }));
        }
        refresh.notify.notify_one();
    }

    async fn refresh_tools(
        &self,
        peer: Peer<RoleClient>,
        cancellation: &CancellationToken,
        shutdown: &CancellationToken,
    ) {
        let generation = self.next_list_generation();
        let timeout = self.timeout();
        let result = tokio::select! {
            result = tokio::time::timeout(timeout, peer.list_all_tools()) => result,
            () = cancellation.cancelled() => return,
            () = shutdown.cancelled() => return,
            () = self.superseded.cancelled() => return,
        };
        if cancellation.is_cancelled() || shutdown.is_cancelled() {
            return;
        }
        match result {
            Ok(Ok(tools)) => self.publish_tools(generation, tools),
            Ok(Err(error)) => {
                if self.service_auth_failure(&error).is_none() {
                    self.publish_refresh_failure(
                        generation,
                        format!("tools/list refresh failed: {error}"),
                    );
                }
            }
            Err(_) => {
                self.publish_refresh_failure(generation, "tools/list refresh timed out".into());
            }
        }
    }

    fn reset_tool_refresh(&self) {
        let mut refresh = self
            .tool_refresh
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        refresh.cancel();
        *refresh = ToolRefreshDebounce::default();
    }

    fn cancel_tool_refresh_task(&self) {
        let mut refresh = self
            .tool_refresh
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        refresh.cancel();
    }

    fn cancel_tool_refresh(&self) {
        self.cancel_tool_refresh_task();
        self.next_list_generation();
    }

    fn superseded_error(&self) -> ToolError {
        ToolError::execution(format!("MCP server `{}` was superseded", self.name))
    }

    fn publish_tools(&self, generation: u64, tools: Vec<Tool>) {
        self.publish_tools_before_commit(generation, tools, || {});
    }

    fn publish_refresh_failure(&self, generation: u64, message: String) {
        self.publish_refresh_failure_before_commit(generation, message, || {});
    }

    fn publish_refresh_failure_before_commit(
        &self,
        generation: u64,
        message: String,
        before_commit: impl FnOnce(),
    ) {
        before_commit();
        let _publication = self.publication.lock().unwrap_or_else(|p| p.into_inner());
        if self.list_generation.load(Ordering::Acquire) == generation {
            self.fail(message);
        }
    }

    fn publish_tools_before_commit(
        &self,
        generation: u64,
        tools: Vec<Tool>,
        before_commit: impl FnOnce(),
    ) {
        // The server's `include_tools` and `exclude_tools`, over the names it
        // lists, before any tool is published.
        let listed = tools.len();
        let server_tools = tools
            .iter()
            .map(|tool| cookie_agent_protocol::McpServerTool {
                name: tool.name.to_string(),
                filtered: !self.loaded.config.publishes_tool(tool.name.as_ref()),
                always_load: self.loaded.config.always_loads_tool(tool.name.as_ref()),
            })
            .collect::<Vec<_>>();
        let converted = tools
            .into_iter()
            .filter(|tool| self.loaded.config.publishes_tool(tool.name.as_ref()))
            .map(|tool| convert_tool(&self.name, &self.sanitized_name, tool))
            .collect::<Result<Vec<_>, _>>();
        before_commit();
        let publication = self.publication.lock().unwrap_or_else(|p| p.into_inner());
        // A late list_changed cannot restore a failed server; only a new connect can.
        if self.current_state() == McpServerState::Failed
            || self.superseded.is_cancelled()
            || self.list_generation.load(Ordering::Acquire) != generation
        {
            return;
        }
        let converted = match converted {
            Ok(tools) => tools,
            Err(error) => {
                self.fail(error.message());
                return;
            }
        };
        let filtered = listed - converted.len();
        let listing_changed = {
            let mut current = self
                .server_tools
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let changed = *current != server_tools;
            *current = server_tools;
            changed
        };
        self.filtered_tools.store(filtered, Ordering::Release);
        let unchanged = {
            let current = self
                .tools
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            current.len() == converted.len()
                && current.iter().zip(&converted).all(|(current, refreshed)| {
                    current.raw_name == refreshed.raw_name
                        && current.spec.name == refreshed.spec.name
                        && current.spec.description == refreshed.spec.description
                        && current.spec.parameters == refreshed.spec.parameters
                })
        };
        if unchanged {
            drop(publication);
            if listing_changed && self.current_state() == McpServerState::Connected {
                self.set_status(McpServerState::Connected, None);
            }
            return;
        }
        let Some(registry) = self.registry.upgrade() else {
            return;
        };
        let reserved = registry
            .reserved_names
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut claimed = registry
            .claimed_names
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        claimed.retain(|_, owner| owner != &self.name);
        let mut local = HashSet::new();
        for tool in &converted {
            if reserved.contains(&tool.spec.name) || !local.insert(tool.spec.name.clone()) {
                drop(claimed);
                drop(reserved);
                self.fail(format!(
                    "MCP server `{}` generated colliding tool name `{}`",
                    self.name, tool.spec.name
                ));
                return;
            }
            if claimed.contains_key(&tool.spec.name) {
                drop(claimed);
                drop(reserved);
                self.fail(format!(
                    "MCP server `{}` generated colliding tool name `{}`",
                    self.name, tool.spec.name
                ));
                return;
            }
        }
        for tool in &converted {
            claimed.insert(tool.spec.name.clone(), self.name.clone());
        }
        drop(claimed);
        drop(reserved);
        *self.tools.lock().unwrap_or_else(|p| p.into_inner()) = converted;
        drop(publication);
        if self.current_state() == McpServerState::Connected {
            self.set_status(McpServerState::Connected, None);
        }
    }
}

#[async_trait]
impl ToolProvider for McpRegistry {
    fn provider_id(&self) -> &'static str {
        "mcp"
    }

    fn tool_source(&self, tool_name: &str) -> Option<ProvidedToolSource> {
        self.publisher(tool_name)
            .map(|server| ProvidedToolSource::Mcp {
                server: server.name.clone(),
            })
    }

    fn source_summary(&self, tool_name: &str) -> Option<String> {
        self.publisher(tool_name)?
            .instructions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn always_load(&self, tool_name: &str) -> bool {
        self.publisher(tool_name).is_some_and(|server| {
            server
                .raw_tool_name(tool_name)
                .is_some_and(|raw| server.loaded.config.always_loads_tool(&raw))
        })
    }

    fn tools_for_session(&self, _ctx: &SessionToolContext) -> Result<Vec<ToolSpec>, ToolError> {
        Ok(self
            .servers()
            .into_iter()
            .flat_map(|server| {
                server
                    .tools
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .iter()
                    .map(|tool| tool.spec.clone())
                    .collect::<Vec<_>>()
            })
            .collect())
    }

    fn get_permission_name(_tool_name: &str) -> Result<Option<&'static str>, ToolError> {
        Ok(Some("mcp"))
    }

    fn get_permission_resource(
        &self,
        tool_name: &str,
        _arguments: &Value,
    ) -> Result<(Option<&'static str>, Option<String>), ToolError> {
        let owned = self
            .servers()
            .into_iter()
            .any(|server| tool_name.starts_with(&format!("{}_", server.sanitized_name)));
        if !owned {
            return Err(ToolError::execution(format!(
                "unknown MCP tool `{tool_name}`"
            )));
        }
        Ok((Some("mcp"), Some(tool_name.to_owned())))
    }

    fn get_display_argument(&self, name: &str, _arguments: &Value) -> Result<String, ToolError> {
        Ok(name.to_owned())
    }

    fn presentation(&self, call: &ToolCall) -> PreparedPresentation {
        let presentation = cookie_agent_runtime_api::tool_presentation(&call.name, &call.name)
            .with_hint(ToolHint::GENERIC);
        match call.arguments.as_object() {
            Some(arguments) if !arguments.is_empty() => {
                presentation.with_arguments([DisplayBlock::Json {
                    value: call.arguments.clone(),
                }])
            }
            _ => presentation,
        }
    }

    async fn prepare(
        &self,
        _ctx: ToolPreparationContext,
        call: ToolCall,
    ) -> Result<PreparedTool, ToolError> {
        let (server, raw_name) = self.resolve_tool(&call.name)?;
        let arguments = call
            .arguments
            .as_object()
            .cloned()
            .ok_or_else(|| ToolError::execution("MCP tool arguments must be an object"))?;
        let normalized = Value::Object(arguments.clone());
        PreparedTool::declared(
            normalized,
            None,
            Box::new(McpExecutor {
                server,
                generated_name: call.name,
                raw_name,
                arguments,
                call_id: call.id,
            }),
        )
    }
}

struct McpExecutor {
    server: Arc<ServerRuntime>,
    generated_name: String,
    raw_name: String,
    arguments: Map<String, Value>,
    call_id: ToolCallId,
}

#[async_trait]
impl PreparedExecutor for McpExecutor {
    async fn revalidate(&self) -> Result<(), ToolError> {
        if self.server.raw_tool_name(&self.generated_name).as_deref() != Some(&self.raw_name) {
            return Err(ToolError::operation_changed(
                "MCP tool list changed after approval",
            ));
        }
        Ok(())
    }

    async fn execute(
        self: Box<Self>,
        context: ToolExecutionContext,
    ) -> Result<ToolCompletion, ToolError> {
        let result: Result<ToolResult, ToolError> = async move {
            self.revalidate().await?;
            let params = CallToolRequestParams::new(self.raw_name.clone())
                .with_arguments(self.arguments.clone());
            let timeout = self.server.timeout();
            if self.server.current_state() == McpServerState::Reconnecting {
                return Err(ToolError::runtime_unavailable(format!(
                    "MCP server `{}` is reconnecting",
                    self.server.name
                )));
            }
            let deadline = tokio::time::Instant::now() + timeout;
            // A connect or a reconnect may hold the connection a moment; the
            // call's timeout and its cancellation cover that wait. The lock is
            // held only to copy the peer and its drop signal.
            let peer = tokio::select! {
                service = self.server.service.lock() => {
                    service.as_ref().map(|service| {
                        (service.peer().clone(), service.service().lost.clone())
                    })
                }
                () = context.cancellation.cancelled() => {
                    return Err(ToolError::execution("MCP tool call cancelled"));
                }
                () = tokio::time::sleep_until(deadline) => {
                    return Err(self.timed_out());
                }
            };
            let Some((peer, lost)) = peer else {
                return Err(ToolError::runtime_unavailable(format!(
                    "MCP server `{}` is not connected",
                    self.server.name
                )));
            };
            let result = self.call(&peer, &lost, params, deadline, &context).await;
            map_tool_result(&context, &self.generated_name, result?)
        }
        .await;
        result.map(|result| {
            let failed = result.metadata["mcp"]["is_error"] == true;
            let mut completion = ToolCompletion::single(result);
            completion.failed = failed;
            completion
        })
    }
}

impl McpExecutor {
    /// Sends the `tools/call` request over `peer` and waits for its result
    /// until `deadline`. A call that is cancelled or times out tells the server with
    /// `notifications/cancelled` and stops waiting at once.
    async fn call(
        &self,
        peer: &Peer<RoleClient>,
        lost: &CancellationToken,
        params: CallToolRequestParams,
        deadline: tokio::time::Instant,
        context: &ToolExecutionContext,
    ) -> Result<CallToolResult, ToolError> {
        let (registration, updates, overflow) = CallProgress::channel();
        let mut request = CallToolRequest::new(params);
        // Local-only marker. The transport binds it to rmcp's actual token
        // before sending; a queued request does not keep the route alive.
        request.extensions.insert(Arc::downgrade(&registration));
        let request = ClientRequest::CallToolRequest(request);
        let timeout = tokio::time::sleep_until(deadline);
        tokio::pin!(timeout);
        let sent = tokio::select! {
            biased;
            () = context.cancellation.cancelled() => return Err(ToolError::execution("MCP tool call cancelled")),
            () = &mut timeout => return Err(self.timed_out()),
            sent = peer.send_cancellable_request(request, PeerRequestOptions::no_options()) => sent,
        };
        let mut handle = sent.map_err(|error| self.service_error(error, lost))?;
        let outcome = {
            let forward = progress::forward(updates, &overflow, self.call_id, &context.progress);
            tokio::pin!(forward);
            let mut forwarded = false;
            let outcome = loop {
                tokio::select! {
                    biased;
                    reply = &mut handle.rx => break Ok(reply.unwrap_or(Err(rmcp::ServiceError::TransportClosed))),
                    () = context.cancellation.cancelled() => break Err("cancelled"),
                    () = &mut timeout => break Err("timed out"),
                    () = &mut forward, if !forwarded => forwarded = true,
                }
            };
            drop(registration);
            // The reply is authoritative. A sink that stops reading cannot
            // make a completed tool fail or leave a forwarding task behind.
            if !forwarded && matches!(&outcome, Ok(Ok(_) | Err(rmcp::ServiceError::McpError(_)))) {
                let drain_until =
                    deadline.min(tokio::time::Instant::now() + MCP_PROGRESS_DRAIN_GRACE);
                tokio::select! {
                    biased;
                    () = context.cancellation.cancelled() => {}
                    () = tokio::time::sleep_until(drain_until) => {}
                    () = &mut forward => {}
                }
            }
            outcome
        };
        let reply = match outcome {
            Ok(reply) => reply.map_err(|error| self.service_error(error, lost))?,
            Err(reason) => {
                // The route and the forwarding future are already dropped.
                // Telling the server is best effort and must not hold the call.
                let _ = tokio::time::timeout(
                    MCP_CANCEL_NOTIFICATION_TIMEOUT,
                    handle.cancel(Some(format!("tool call {reason}"))),
                )
                .await;
                return Err(if reason == "timed out" {
                    self.timed_out()
                } else {
                    ToolError::execution(format!("MCP tool call {reason}"))
                });
            }
        };
        match reply {
            ServerResult::CallToolResult(result) => Ok(result),
            ServerResult::InputRequiredResult(_) => Err(ToolError::execution(
                "MCP server asked for input during the call, which is not supported",
            )),
            _ => Err(self.service_error(rmcp::ServiceError::UnexpectedResponse, lost)),
        }
    }

    /// The failure of a call the server did not answer within its
    /// `timeout_ms`: a `timeout`, naming the server, the tool, and the limit.
    fn timed_out(&self) -> ToolError {
        ToolError::Timeout(format!(
            "MCP server `{}` did not answer `{}` within {} ms (its `timeout_ms`), so the call \
             was stopped; the tool may have done part of its work. Call it again if that is \
             safe, or ask the user to raise the server's `timeout_ms` if the tool needs longer.",
            self.server.name,
            self.raw_name,
            self.server.timeout().as_millis()
        ))
    }

    fn service_error(&self, error: rmcp::ServiceError, lost: &CancellationToken) -> ToolError {
        match self.server.service_auth_failure(&error) {
            Some(error) => error,
            None if matches!(error, rmcp::ServiceError::TransportClosed) => {
                // A closed old peer must not mark its replacement lost.
                lost.cancel();
                ToolError::runtime_unavailable(format!(
                    "MCP server `{}` disconnected during the call",
                    self.server.name
                ))
            }
            None => ToolError::execution(error.to_string()),
        }
    }
}

fn convert_tool(server: &str, sanitized_server: &str, tool: Tool) -> Result<CachedTool, ToolError> {
    let generated = format!("{}_{}", sanitized_server, sanitize_name(tool.name.as_ref()));
    let description = format!(
        "[{server}] {}",
        tool.description.as_deref().unwrap_or("MCP tool")
    );
    let mut schema = tool.input_schema.as_ref().clone();
    schema.insert("type".into(), Value::String("object".into()));
    schema.insert("additionalProperties".into(), Value::Bool(false));
    Ok(CachedTool {
        raw_name: tool.name.into_owned(),
        spec: ToolSpec {
            background: false,
            background_default: false,
            collision: Default::default(),
            output: Default::default(),
            concurrency: ToolConcurrency::Parallel,
            // External opt-out requires a future extension-protocol capability.
            result_truncation: Default::default(),
            name: generated,
            permission_name: Some("mcp".into()),
            description,
            parameters: Value::Object(schema),
        },
    })
}

fn map_tool_result(
    context: &ToolExecutionContext,
    tool_name: &str,
    result: rmcp::model::CallToolResult,
) -> Result<ToolResult, ToolError> {
    let mut output = Vec::new();
    // The retained attachment each placeholder in `output` stands for.
    let mut media = HashMap::new();
    let mut attachments = Vec::new();
    let mut emitted_attachments = Vec::new();
    for block in result.content {
        match block {
            ContentBlock::Text(text) => output.push(text.text),
            ContentBlock::Image(image) => {
                if !mcp_attachment_budget_remaining(&attachments, &emitted_attachments) {
                    output.push(
                        "[MCP image attachment omitted: combined attachment limit reached]".into(),
                    );
                    continue;
                }
                match retain_base64_attachment(context, image.mime_type, &image.data) {
                    Ok(retained) => {
                        let artifact = retained.attachment.artifact_ref();
                        if route_mcp_attachment(
                            retained,
                            &mut attachments,
                            &mut emitted_attachments,
                        ) {
                            output.push("[MCP image attachment]".into());
                            media.insert(output.len() - 1, artifact);
                        } else {
                            output.push(
                                "[MCP image attachment omitted: combined attachment limit reached]"
                                    .into(),
                            );
                        }
                    }
                    Err(McpAttachmentError::Invalid(error)) => {
                        output.push(format!("[Invalid MCP image content: {error}]"));
                    }
                    Err(McpAttachmentError::Gated(error)) => {
                        return Err(ToolError::Failed(error));
                    }
                }
            }
            ContentBlock::Audio(audio) => {
                if !mcp_attachment_budget_remaining(&attachments, &emitted_attachments) {
                    output.push(
                        "[MCP audio attachment omitted: combined attachment limit reached]".into(),
                    );
                    continue;
                }
                match retain_base64_attachment(context, audio.mime_type, &audio.data) {
                    Ok(retained) => {
                        let artifact = retained.attachment.artifact_ref();
                        if route_mcp_attachment(
                            retained,
                            &mut attachments,
                            &mut emitted_attachments,
                        ) {
                            output.push("[MCP audio attachment]".into());
                            media.insert(output.len() - 1, artifact);
                        } else {
                            output.push(
                                "[MCP audio attachment omitted: combined attachment limit reached]"
                                    .into(),
                            );
                        }
                    }
                    Err(McpAttachmentError::Invalid(error)) => {
                        output.push(format!("[Invalid MCP audio content: {error}]"));
                    }
                    Err(McpAttachmentError::Gated(error)) => {
                        return Err(ToolError::Failed(error));
                    }
                }
            }
            ContentBlock::Resource(resource) => match resource.resource {
                ResourceContents::TextResourceContents { uri, text, .. } => {
                    output.push(format!("[{uri}]\n{text}"));
                }
                ResourceContents::BlobResourceContents {
                    uri,
                    mime_type,
                    blob,
                    ..
                } => {
                    if !mcp_attachment_budget_remaining(&attachments, &emitted_attachments) {
                        output.push(format!(
                            "[MCP embedded resource unavailable: {uri}: combined attachment limit reached]"
                        ));
                        continue;
                    }
                    match retain_base64_attachment(
                        context,
                        mime_type.unwrap_or_else(|| "application/octet-stream".into()),
                        &blob,
                    ) {
                        Ok(retained) => {
                            let artifact = retained.attachment.artifact_ref();
                            let routed = route_mcp_attachment(
                                retained,
                                &mut attachments,
                                &mut emitted_attachments,
                            );
                            output.push(if routed {
                                format!("[MCP embedded resource attachment: {uri}]")
                            } else {
                                format!(
                                    "[MCP embedded resource unavailable: {uri}: combined attachment limit reached]"
                                )
                            });
                            if routed {
                                media.insert(output.len() - 1, artifact);
                            }
                        }
                        Err(McpAttachmentError::Invalid(error)) => output.push(format!(
                            "[MCP embedded resource unavailable: {uri}: {error}]"
                        )),
                        Err(McpAttachmentError::Gated(error)) => {
                            return Err(ToolError::Failed(error));
                        }
                    }
                }
                _ => output.push("[Unsupported MCP embedded resource]".into()),
            },
            ContentBlock::ResourceLink(link) => {
                output.push(format!("[MCP resource link: {} ({})]", link.name, link.uri))
            }
            _ => output.push("[Unsupported MCP content block]".into()),
        }
    }
    let text_output = output.join("\n");
    let structured_content = result.structured_content.filter(|structured| {
        !output
            .iter()
            .chain(std::iter::once(&text_output))
            .any(|text| serde_json::from_str::<Value>(text).ok().as_ref() == Some(structured))
    });
    let mut metadata = serde_json::json!({
        "mcp": {
            "is_error": result.is_error.unwrap_or(false),
        }
    });
    let mut display = result_display(&output, &mut media);
    if let Some(structured) = structured_content {
        display.push(Open::Known(DisplayBlock::Json {
            value: structured.clone(),
        }));
        metadata["mcp"]["structured_content"] = structured;
    }
    let additional_messages = if emitted_attachments.is_empty() {
        Vec::new()
    } else {
        vec![
            ToolEmittedMessage::new(
                ToolEmittedMessageRole::User,
                emitted_attachments
                    .into_iter()
                    .map(ToolEmittedContent::File)
                    .collect(),
            )
            .map_err(|error| ToolError::execution(error.to_string()))?,
        ]
    };
    Ok(ToolResult {
        display: cookie_agent_protocol::fit_result_display(display),
        background: None,
        retained_output: None,
        title: safe_title(tool_name),
        output: text_output,
        metadata,
        attachments,
        additional_messages,
        loaded_tools: Vec::new(),
    })
}

/// What clients see of a result's `output` parts: consecutive text as one
/// `text` block, as the output joins it, and each retained attachment as the
/// `media` it is instead of its placeholder.
fn result_display(
    output: &[String],
    media: &mut HashMap<usize, cookie_agent_protocol::ArtifactRef>,
) -> Vec<Open<DisplayBlock>> {
    let mut display = Vec::new();
    for (index, part) in output.iter().enumerate() {
        if let Some(artifact) = media.remove(&index) {
            display.push(Open::Known(DisplayBlock::Media {
                artifact,
                alt: None,
            }));
            continue;
        }
        match display.last_mut() {
            Some(Open::Known(DisplayBlock::Text { text, .. })) => {
                text.push('\n');
                text.push_str(part);
            }
            _ => display.push(Open::Known(DisplayBlock::text(part.clone()))),
        }
    }
    display
}

#[derive(Debug)]
enum McpAttachmentError {
    /// Malformed or undecodable content; reported inline, the call still succeeds.
    Invalid(String),
    /// Rejected by the media gate; fails the tool result like `read` does.
    Gated(String),
}

#[derive(Debug)]
struct RetainedMcpAttachment {
    attachment: ToolAttachment,
    delivery: cookie_agent_runtime_api::media::AttachmentGate,
}

fn route_mcp_attachment(
    retained: RetainedMcpAttachment,
    attachments: &mut Vec<ToolAttachment>,
    emitted_attachments: &mut Vec<ToolAttachment>,
) -> bool {
    if !mcp_attachment_budget_remaining(attachments, emitted_attachments) {
        return false;
    }
    match retained.delivery {
        cookie_agent_runtime_api::media::AttachmentGate::AttachToolResult => {
            attachments.push(retained.attachment)
        }
        cookie_agent_runtime_api::media::AttachmentGate::DeliverViaUserTurn => {
            emitted_attachments.push(retained.attachment);
        }
        cookie_agent_runtime_api::media::AttachmentGate::RejectUnsupportedModel
        | cookie_agent_runtime_api::media::AttachmentGate::RejectUnsupportedFamily
        | cookie_agent_runtime_api::media::AttachmentGate::RejectTooLarge { .. } => {
            unreachable!("rejected MCP attachment gates return an error")
        }
    }
    true
}

fn mcp_attachment_budget_remaining(
    attachments: &[ToolAttachment],
    emitted_attachments: &[ToolAttachment],
) -> bool {
    attachments.len().saturating_add(emitted_attachments.len()) < ToolResult::MAX_ATTACHMENTS
}

fn retain_base64_attachment(
    context: &ToolExecutionContext,
    mime_type: String,
    data: &str,
) -> Result<RetainedMcpAttachment, McpAttachmentError> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|error| McpAttachmentError::Invalid(error.to_string()))?;
    let mut delivery = cookie_agent_runtime_api::media::AttachmentGate::AttachToolResult;
    let sniffed =
        cookie_agent_runtime_api::media::approved_media_type(std::path::Path::new(""), &bytes)
            .map_err(|error| McpAttachmentError::Invalid(error.to_string()))?;
    let retained_mime = if mime_type.is_empty() || mime_type == "application/octet-stream" {
        sniffed.unwrap_or(mime_type.as_str())
    } else {
        mime_type.as_str()
    };
    let attachment = if let Some(mime) = sniffed {
        if cookie_agent_runtime_api::media::canonical_video_mime_type(mime)
            != cookie_agent_runtime_api::media::canonical_video_mime_type(retained_mime)
        {
            return Err(McpAttachmentError::Invalid(format!(
                "attachment MIME mismatch: declared {retained_mime}, validated {mime}"
            )));
        }
        let gate = cookie_agent_runtime_api::media::gate_attachment(
            &context.turn_context.input_media,
            mime,
            bytes.len() as u64,
        );
        if let Some(error) = cookie_agent_runtime_api::media::attachment_gate_error(
            gate,
            mime,
            &context.turn_context.model,
            &context.turn_context.adapter,
        ) {
            return Err(McpAttachmentError::Gated(error));
        }
        delivery = gate;
        context.retain_validated_attachment(retained_mime, None, &bytes)
    } else {
        context.retain_attachment(retained_mime, None, &bytes)
    }
    .map_err(|error| McpAttachmentError::Invalid(error.to_string()))?;
    Ok(RetainedMcpAttachment {
        attachment,
        delivery,
    })
}

fn safe_title(value: &str) -> SafeDisplayText {
    let mut title = String::new();
    for character in value.chars() {
        let character = if character.is_control() {
            ' '
        } else {
            character
        };
        if title.len() + character.len_utf8() > SafeDisplayText::MAX_BYTES {
            break;
        }
        title.push(character);
    }
    SafeDisplayText::new(title).expect("sanitized MCP title")
}

#[cfg(test)]
#[path = "../../../test-support/eventually.rs"]
mod eventually;
#[cfg(test)]
mod tests;

/// Keeps `task`, to wait for at shutdown, and lets go of those that ended: a
/// finished task holds its memory until its handle drops, and a server that
/// connects on demand starts one every time.
fn keep_connection_task(
    tasks: &mut Vec<tokio::task::JoinHandle<()>>,
    task: tokio::task::JoinHandle<()>,
) {
    tasks.retain(|task| !task.is_finished());
    tasks.push(task);
}

#[cfg(test)]
mod connection_task_tests {
    #[tokio::test]
    async fn ended_connection_tasks_are_let_go() {
        let mut tasks = Vec::new();
        let ended = tokio::spawn(async {});
        while !ended.is_finished() {
            tokio::task::yield_now().await;
        }
        super::keep_connection_task(&mut tasks, ended);
        let waiting = tokio::spawn(std::future::pending::<()>());
        super::keep_connection_task(&mut tasks, waiting);
        assert_eq!(tasks.len(), 1, "only the one still running");
        let next = tokio::spawn(std::future::pending::<()>());
        super::keep_connection_task(&mut tasks, next);
        assert_eq!(tasks.len(), 2);
        for task in tasks {
            task.abort();
        }
    }
}
