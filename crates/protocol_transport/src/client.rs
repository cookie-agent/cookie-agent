//! Shared protocol-10 JSON-RPC client session.

mod runtime;

use std::{
    collections::HashMap,
    fmt,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use crate::rt;
use cookie_agent_protocol::{
    ApprovalListParams, ApprovalListResult, ApprovalRespondParams, ApprovalRespondResult,
    ClientEvent, ClientHello, ClientIdentity, ClientKind, ClientSubscriptionMessage, EventOrigin,
    EventsSubscribeParams, HandshakeToken, JsonRpcError, JsonRpcId, JsonRpcVersion,
    McpAuthBeginParams, McpAuthBeginResult, McpAuthCancelParams, McpAuthCancelResult,
    McpAuthCompleteParams, McpAuthCompleteResult, McpServerAddParams, McpServerEditParams,
    McpServerListParams, McpServerListResult, McpServerMutationResult, McpServerNameParams,
    McpServerPersistParams, McpServerReconnectParams, McpServerSetEnabledParams, MessageFrame,
    RunCancelParams, RunCancelResult, RunStartParams, RunStartResult, ServerHello,
    SessionCompactParams, SessionCompactResult, SessionCreateParams, SessionCreateResult,
    SessionForkParams, SessionForkResult, SessionGetParams, SessionGetResult, SessionGoalGetParams,
    SessionGoalGetResult, SessionGoalLifecycleParams, SessionGoalLifecycleResult,
    SessionGoalSetParams, SessionGoalSetResult, SessionId, SessionListParams, SessionListResult,
    SessionPermissionClearParams, SessionPermissionGetParams, SessionPermissionGetResult,
    SessionPermissionMutationResult, SessionPermissionPreviewParams,
    SessionPermissionPreviewResult, SessionPermissionSetParams,
    SessionPermissionSuggestionsSetParams, SessionRenameParams, SessionRenameResult,
    SessionResumeParams, SessionResumeResult, SessionRevertParams, SessionRevertResult,
    SessionSetPermissionModeParams, SessionSetPermissionModeResult, SessionTreeParams,
    SessionTreeResult, SessionUsageParams, SessionUsageResult, SkillsGetParams, SkillsGetResult,
    SkillsListParams, SkillsListResult, Transport, TransportError,
};
use jiff::Timestamp;
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};
use serde_json::{Value, value::RawValue};
use thiserror::Error;
use tokio::sync::{Mutex, mpsc, oneshot};
use zeroize::{Zeroize, Zeroizing};

const COMMAND_QUEUE_CAPACITY: usize = 128;
const RECOVERY_ATTEMPTS: usize = 6;
/// The waits between recovery attempts: 50 ms, doubling up to 5 s.
/// How often [`Client::wait_ready`] asks a starting daemon for its status.
pub const READY_POLL: Duration = Duration::from_millis(250);

const RECOVERY_BACKOFF: cookie_agent_identity::Backoff =
    cookie_agent_identity::Backoff::new(Duration::from_millis(50), Duration::from_secs(5));
/// How long the daemon may take to answer one replay page once its request
/// has been written, the page's transfer included. It bounds the daemon's
/// work, not this client's queue. A page holds at most 1 MiB before the
/// daemon compresses it, so this fails only on links slower than about
/// 70 KB/s, or a few times slower with compression.
const REPLAY_RESPONSE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long one replay page may wait in this client's own queue to be written.
const REPLAY_QUEUE_TIMEOUT: Duration = Duration::from_secs(30);
/// Events per replay page. Pages keep each response small enough to answer
/// well inside [`REPLAY_RESPONSE_TIMEOUT`] however long the session is.
const REPLAY_PAGE_EVENTS: std::num::NonZeroU32 = std::num::NonZeroU32::new(2_000).unwrap();

/// How a client's replays read a session's history.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum HistoryReading {
    /// Every stored event, from the start.
    #[default]
    Full,
    /// The display view, newest first: a window of the newest events, with
    /// `event.page` for what it leaves out ([`ReplayHistory`]).
    Newest,
}

impl HistoryReading {
    /// The view its replays ask for.
    #[must_use]
    pub const fn view(self) -> cookie_agent_protocol::EventsView {
        match self {
            Self::Full => cookie_agent_protocol::EventsView::Full,
            Self::Newest => cookie_agent_protocol::EventsView::Display,
        }
    }

    const fn code(self) -> u8 {
        match self {
            Self::Full => 0,
            Self::Newest => 1,
        }
    }

    const fn of_code(code: u8) -> Self {
        match code {
            1 => Self::Newest,
            _ => Self::Full,
        }
    }
}

/// What a replay in the display view adds to its events (client protocol
/// 1.59.0): a replay without it holds every stored event, whole.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReplayHistory {
    /// A newest-first replay's window: what to fold before its events and
    /// what it left out. A replay from a cursor has none.
    pub window: Option<ReplayWindow>,
    /// The tool results among the replay's events the view cut.
    pub cut: Vec<cookie_agent_protocol::CutOutput>,
}

/// What precedes a newest-first replay's events
/// ([`cookie_agent_protocol::HistoryWindow`]), its header read as this
/// build reads events: one it cannot read is left out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReplayWindow {
    pub header: Vec<cookie_agent_protocol::StoredEvent>,
    pub older_cursor: Option<u64>,
    pub gap: Option<cookie_agent_protocol::HistoryGap>,
}

/// An `event.page` answer as this build reads it: events it cannot read
/// are in `events` as unknown payloads, and left out of `header`.
#[derive(Clone, Debug)]
pub struct EventsPage {
    pub events: Vec<ClientEvent>,
    /// What [`Self::header_kind`] says of the page's header.
    pub header: Vec<cookie_agent_protocol::StoredEvent>,
    /// What the daemon was asked for of the header: the request's `header`.
    pub header_kind: cookie_agent_protocol::PageHeader,
    pub older_cursor: Option<u64>,
    pub cut: Vec<cookie_agent_protocol::CutOutput>,
}

/// The sole ordered delivery stream consumed by the UI.
///
/// The connection task is its only producer. Replays are injected into this
/// stream before the live notifications buffered while their RPC is in flight.
///
/// The client reads events as [`ClientEvent`]s: one this build cannot read is
/// delivered as [`ClientDelivery::UnknownEvent`] in its place, so that it
/// still advances the session's sequence, and live-only output it cannot read
/// is dropped.
#[derive(Clone, Debug)]
pub enum ClientDelivery {
    Live {
        message: Box<cookie_agent_protocol::EventSubscriptionMessage>,
        generation: u64,
    },
    ReplayStart {
        session_id: SessionId,
        generation: u64,
        final_seq: u64,
        rebuild: bool,
        /// Present when the replay is in the display view.
        history: Option<Box<ReplayHistory>>,
    },
    ReplayEvent {
        session_id: SessionId,
        generation: u64,
        final_seq: u64,
        event: Box<cookie_agent_protocol::StoredEvent>,
    },
    /// A durable event this build could not read, live or in a replay (with
    /// the replay's `final_seq`). It advances the session's sequence and
    /// changes nothing else.
    UnknownEvent {
        event: Box<cookie_agent_protocol::UnknownEvent>,
        generation: u64,
        replay_final_seq: Option<u64>,
    },
    ReplayEnd {
        session_id: SessionId,
        generation: u64,
        final_seq: u64,
    },
    PluginEvent(cookie_agent_protocol::ExtensionBusEventParams),
    RecoveryFailed {
        session_id: Option<SessionId>,
        error: String,
    },
    Disconnected {
        error: String,
    },
    RuntimeChanged(Box<cookie_agent_protocol::RuntimeChangedNotification>),
    SessionsChanged(Box<cookie_agent_protocol::SessionsChangedNotification>),
    /// MCP server configuration or status changed; refetch
    /// `mcp.server.list`. Carries connection failures for subscribed
    /// sessions.
    McpChanged(cookie_agent_protocol::McpChangedNotification),
    /// A runtime template or instance status changed; refetch
    /// `runtime.list`. Carries instance failures for subscribed sessions.
    RuntimesChanged(cookie_agent_protocol::RuntimesChangedNotification),
    /// A subscribed session's background calls changed.
    BackgroundChanged(cookie_agent_protocol::BackgroundChangedNotification),
    /// A plugin's status changed; refetch `plugin.list`.
    PluginsChanged(cookie_agent_protocol::PluginsChangedNotification),
    /// The machine registry changed, or a runtime joined a new machine;
    /// refetch `machine.list` and `runtime.list`.
    MachinesChanged(cookie_agent_protocol::MachinesChangedNotification),
    /// A memory file changed through the daemon; refetch `memory.list`.
    MemoryChanged(cookie_agent_protocol::MemoryChangedNotification),
    /// An asset was written, renamed, or deleted (client protocol 1.67.0).
    AssetsChanged(cookie_agent_protocol::AssetsChangedNotification),
    /// A share link was made, changed, revoked, or removed (client
    /// protocol 1.86.0); refetch `share.list`.
    SharesChanged(cookie_agent_protocol::SharesChangedNotification),
    UpdateChanged(cookie_agent_protocol::UpdateChangedNotification),
    /// The star card's state changed (client protocol 1.106.0); ask
    /// `star.status` again.
    StarChanged(cookie_agent_protocol::StarChangedNotification),
    /// A project was created, changed, or deleted; refetch
    /// `project.list`.
    ProjectsChanged(cookie_agent_protocol::ProjectsChangedNotification),
    /// A cron job was created, changed, fired, or deleted; refetch
    /// `cron.list`.
    CronsChanged(cookie_agent_protocol::CronsChangedNotification),
    /// A webhook was created, changed, received an event, or was deleted;
    /// refetch `webhook.list`.
    WebhooksChanged(cookie_agent_protocol::WebhooksChangedNotification),
    /// A forward was made, changed, or deleted, or its status or counts
    /// moved (client protocol 1.109.0); refetch `forward.list`.
    ForwardsChanged(cookie_agent_protocol::ForwardsChangedNotification),
    /// A copy, move, or upload of files changed (client protocol
    /// 1.115.0): its whole state.
    FilesOpChanged(Box<cookie_agent_protocol::FilesOp>),
    /// The push subscriptions changed; refetch `notification.get`.
    NotificationsChanged(cookie_agent_protocol::NotificationsChangedNotification),
    /// The daemon's status changed: its phase and what it is busy with.
    DaemonStatus(cookie_agent_protocol::DaemonStatus),
    /// Whether the daemon is set up changed: the new `onboarding.get`
    /// answer.
    OnboardingChanged(Box<cookie_agent_protocol::OnboardingStatus>),
    /// A notification this build could not read was dropped. No call fails
    /// for it; the message says which notification and why.
    Diagnostic {
        message: String,
    },
}

type Deliveries = mpsc::UnboundedSender<ClientDelivery>;

/// Errors returned by the transport or a JSON-RPC operation.
#[derive(Debug, Error)]
pub enum ClientError {
    #[error("transport closed")]
    Closed,
    #[error("transport failed: {0}")]
    Transport(String),
    #[error("invalid JSON-RPC frame: {0}")]
    InvalidFrame(#[from] serde_json::Error),
    #[error("{}", cookie_agent_protocol::diagnostics::rpc(.0))]
    Rpc(JsonRpcError),
    #[error("websocket error: {0}")]
    WebSocket(String),
    /// The connection closed before the daemon answered its handshake, as
    /// when the daemon refuses the WebSocket upgrade. A browser shows a page
    /// no HTTP status for that: it sees only this, with `code` 1006.
    #[error("{}", refused_before_handshake(*.code, .reason))]
    ConnectionRefusedBeforeHandshake { code: u16, reason: String },
    /// A typed request needs a newer version than the handshake negotiated.
    #[error("{method} requires client protocol {since} or later in the same major")]
    UnsupportedMethod {
        method: &'static str,
        since: cookie_agent_protocol::SemVer,
    },
    #[error("a subscription replay is already in progress")]
    ReplayInProgress,
    #[error("subscription replay response timed out")]
    ReplayTimedOut,
    /// The daemon answered with an outcome this build does not know.
    #[error("the daemon answered {method} with `{outcome}`, which this client does not know")]
    UnknownOutcome { method: String, outcome: String },
}

fn refused_before_handshake(code: u16, reason: &str) -> String {
    let mut message = format!("the connection closed before the handshake (code {code})");
    if !reason.is_empty() {
        message.push_str(&format!(": {reason}"));
    }
    message
}

impl ClientError {
    /// What the daemon's error says beyond its message, read per code.
    #[must_use]
    pub fn error_data(&self) -> Option<cookie_agent_protocol::errors::ErrorData> {
        match self {
            Self::Rpc(rpc) => Some(cookie_agent_protocol::errors::ErrorData::of(rpc)),
            _ => None,
        }
    }

    /// The daemon error's stable `data.code`, such as `lock_contention` or
    /// `session_owned_elsewhere`. Clients branch only on it.
    #[must_use]
    pub fn error_code(&self) -> Option<&str> {
        match self {
            Self::Rpc(rpc) => rpc
                .data
                .as_ref()
                .and_then(|data| data.get("code"))
                .and_then(Value::as_str),
            _ => None,
        }
    }

    /// Whether the daemon answered with the registry's `code`.
    #[must_use]
    pub fn is(&self, code: &cookie_agent_protocol::errors::ErrorCode) -> bool {
        self.error_code() == Some(code.code)
    }

    /// The technical detail of a daemon error, shown on request.
    #[must_use]
    pub fn detail(&self) -> Option<String> {
        self.error_data()
            .and_then(|data| data.detail)
            .filter(|detail| !detail.is_empty())
    }
}

#[derive(Clone, Copy)]
struct ReplayRequest {
    session_id: SessionId,
    generation: u64,
    rebuild: bool,
    attempt: u64,
    /// The display view asks a rebuild for the newest events first.
    reading: HistoryReading,
    /// The byte budget of a resume or tail request: the first page asks for
    /// the events after the cursor if they fit, else for the tail.
    resume_bytes: Option<std::num::NonZeroU32>,
}

struct Command {
    id: i64,
    method: String,
    params: SerializedParams,
    replay: Option<ReplayRequest>,
    /// Signalled once the request frame is on the transport.
    written: Option<oneshot::Sender<()>>,
    response: oneshot::Sender<CommandResult>,
}

/// A call's result as the server serialized it, decoded by the caller into
/// the type it expects.
type CommandResult = Result<Box<RawValue>, ClientError>;

struct SerializedParams {
    value: Value,
    sensitive: bool,
}

impl Drop for SerializedParams {
    fn drop(&mut self) {
        if self.sensitive {
            zeroize_json(&mut self.value);
            record_sensitive_serialized_wipe();
        }
    }
}

pub(in crate::client) struct SensitiveJson(Value);

impl SensitiveJson {
    pub(in crate::client) fn object() -> Self {
        Self(Value::Object(serde_json::Map::new()))
    }

    pub(in crate::client) fn object_mut(&mut self) -> &mut serde_json::Map<String, Value> {
        self.0
            .as_object_mut()
            .expect("sensitive JSON owner was created as an object")
    }

    fn take(&mut self) -> Value {
        std::mem::replace(&mut self.0, Value::Null)
    }
}

impl Drop for SensitiveJson {
    fn drop(&mut self) {
        if self.0 != Value::Null {
            zeroize_json(&mut self.0);
            record_sensitive_serialized_wipe();
        }
    }
}

#[derive(Serialize)]
struct BorrowedRequest<'a> {
    jsonrpc: &'static str,
    id: i64,
    method: &'a str,
    params: &'a Value,
}

enum OutboundFrame {
    Public(MessageFrame),
    Sensitive(SensitiveFrame),
}

/// A serialized secret-bearing request retained in a wiping buffer until the
/// transport accepts ownership. Once dispatched, WebSocket/channel/kernel
/// buffers are transport-owned and cannot honestly be promised to be wiped by
/// the TUI.
struct SensitiveFrame {
    text: Zeroizing<String>,
}

impl SensitiveFrame {
    fn new(text: String) -> Self {
        Self {
            text: Zeroizing::new(text),
        }
    }
}

impl fmt::Debug for SensitiveFrame {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SensitiveFrame(<redacted>)")
    }
}

impl Drop for SensitiveFrame {
    fn drop(&mut self) {
        if !self.text.is_empty() {
            self.text.zeroize();
            record_sensitive_frame_wipe();
        }
    }
}

struct PendingCommand {
    replay: Option<ReplayRequest>,
    response: oneshot::Sender<CommandResult>,
}

#[derive(Default)]
struct Subscription {
    /// The last replay's final page registered the live tail (client
    /// protocol 1.64.0).
    live: bool,
    cursor: u64,
    /// Timestamp of the event at `cursor`, when this view received it. A
    /// replay from `cursor` sends it so the server can tell whether a revert
    /// has since replaced that event (`stale_cursor`).
    cursor_timestamp: Option<Timestamp>,
    rollback_cursor: u64,
    rollback_cursor_timestamp: Option<Timestamp>,
    generation: u64,
    next_attempt: u64,
    active_attempt: u64,
    fetching: bool,
    rebuild: bool,
    final_seq: u64,
    final_timestamp: Option<Timestamp>,
    /// Live messages that arrived while a replay was in flight, with the
    /// generation they arrived in.
    buffered: Vec<(ClientSubscriptionMessage, u64)>,
    recovery_requested: Option<bool>,
    /// Earlier pages of the replay attempt `replay_pages_attempt`, held until
    /// its final page arrives and the whole replay is delivered at once.
    replay_pages: Vec<ClientEvent>,
    /// The results those pages cut.
    replay_cut: Vec<cookie_agent_protocol::CutOutput>,
    replay_pages_attempt: u64,
    /// How this session's replays read its history, chosen when it was
    /// last subscribed.
    reading: HistoryReading,
    /// The view unsubscribed: live messages still in flight for the session
    /// are dropped and recovery leaves it alone until it subscribes again.
    closed: bool,
}

impl Subscription {
    fn abort_replay(&mut self) {
        self.cursor = self.rollback_cursor;
        self.cursor_timestamp = self.rollback_cursor_timestamp;
        self.fetching = false;
        self.replay_pages = Vec::new();
        self.replay_cut = Vec::new();
    }
}

struct RecoveryQueue {
    sender: mpsc::UnboundedSender<(bool, Option<SessionId>)>,
    state: StdMutex<RecoveryQueueState>,
}

#[derive(Default)]
struct RecoveryQueueState {
    queued: bool,
    follow_up: bool,
    follow_up_full: bool,
    follow_up_session: Option<SessionId>,
}

enum ConnectionControl {
    RecoveryFailed {
        session_id: Option<SessionId>,
        error: String,
    },
}

/// A cloneable client handle. Calls and the single ordered delivery stream
/// share one serialized message stream, regardless of transport.
#[derive(Clone)]
pub struct Client {
    commands: mpsc::Sender<Command>,
    deliveries: Arc<StdMutex<Option<mpsc::UnboundedReceiver<ClientDelivery>>>>,
    subscriptions: Arc<Mutex<HashMap<SessionId, Subscription>>>,
    recovery: Arc<RecoveryQueue>,
    shutdown: Arc<ClientShutdown>,
    /// The origin the daemon stamps on this connection's events, from the
    /// handshake response.
    origin: Arc<StdMutex<Option<EventOrigin>>>,
    /// The daemon's client protocol version, from the handshake response.
    daemon_version: Arc<StdMutex<Option<cookie_agent_protocol::SemVer>>>,
    /// The mode a new session tree starts in when `session.create` names
    /// none, from the handshake response.
    default_permission_mode: Arc<StdMutex<Option<cookie_agent_protocol::PermissionMode>>>,
    /// How replays read history ([`HistoryReading`]'s code).
    history: Arc<std::sync::atomic::AtomicU8>,
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pending_command_count: Arc<AtomicUsize>,
}

struct ClientShutdown(tokio_util::sync::CancellationToken);

impl Drop for ClientShutdown {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl Client {
    /// Connect an already-created message stream and start its routing task.
    pub fn connect_stream<T>(transport: T) -> Self
    where
        T: Transport + 'static,
    {
        // The connection task is the RPC router and never awaits UI
        // consumption. This sole-consumer queue is lossless; a permanently
        // stalled UI may grow memory, but it is terminal rather than lossy.
        let (delivery_sender, delivery_receiver) = mpsc::unbounded_channel();
        let (commands, command_rx) = mpsc::channel(COMMAND_QUEUE_CAPACITY);
        let deliveries = Arc::new(StdMutex::new(Some(delivery_receiver)));
        let subscriptions = Arc::new(Mutex::new(HashMap::new()));
        let (recovery_sender, recovery_receiver) = mpsc::unbounded_channel();
        let recovery = Arc::new(RecoveryQueue {
            sender: recovery_sender,
            state: StdMutex::new(RecoveryQueueState::default()),
        });
        let (control_sender, control_rx) = mpsc::unbounded_channel();
        let pending_command_count = Arc::new(AtomicUsize::new(0));
        let shutdown = Arc::new(ClientShutdown(tokio_util::sync::CancellationToken::new()));
        rt::spawn(connection_task(
            transport,
            ConnectionTask {
                commands: command_rx,
                controls: control_rx,
                deliveries: delivery_sender,
                subscriptions: subscriptions.clone(),
                recovery: recovery.clone(),
                pending_command_count: pending_command_count.clone(),
                shutdown: shutdown.0.clone(),
            },
        ));
        let client = Self {
            commands,
            deliveries,
            subscriptions,
            recovery: recovery.clone(),
            shutdown,
            origin: Arc::new(StdMutex::new(None)),
            daemon_version: Arc::new(StdMutex::new(None)),
            default_permission_mode: Arc::new(StdMutex::new(None)),
            history: Arc::new(std::sync::atomic::AtomicU8::new(0)),
            #[cfg(all(test, not(target_arch = "wasm32")))]
            pending_command_count,
        };
        spawn_recovery_worker(
            client.commands.clone(),
            client.subscriptions.clone(),
            recovery_receiver,
            recovery,
            control_sender,
            REPLAY_RESPONSE_TIMEOUT,
        );
        client
    }

    /// Complete the versioned protocol handshake as a generic `client` with
    /// a fresh instance id. Long-lived clients that must recognize their own
    /// events across reconnects use [`Self::handshake_as`].
    pub async fn handshake(&self) -> Result<ServerHello, ClientError> {
        self.handshake_as(ClientIdentity::generate(
            ClientKind::new("client").expect("static client kind is valid"),
        ))
        .await
    }

    /// Complete the versioned protocol handshake as `client`. The transport
    /// is expected to have presented the daemon's token (the WebSocket
    /// transport sends it in `Authorization`); [`Self::handshake_with_token`]
    /// sends it in the handshake instead.
    pub async fn handshake_as(&self, client: ClientIdentity) -> Result<ServerHello, ClientError> {
        self.handshake_with(ClientHello::new(client)).await
    }

    /// Complete the versioned protocol handshake as `client`, authenticating
    /// with the daemon's `token` in the handshake, as a browser must: it
    /// cannot set `Authorization` on a WebSocket.
    pub async fn handshake_with_token(
        &self,
        client: ClientIdentity,
        token: HandshakeToken,
    ) -> Result<ServerHello, ClientError> {
        let mut hello = ClientHello::new(client);
        hello.token = Some(token);
        self.handshake_with(hello).await
    }

    /// Complete the protocol handshake with `hello`. A daemon of another
    /// client protocol version refuses it with `unsupported_protocol`, and
    /// a daemon whose version this build cannot speak with is refused here.
    /// A hello carrying a token is sent from wiping buffers.
    pub async fn handshake_with(&self, hello: ClientHello) -> Result<ServerHello, ClientError> {
        let raw: Value = if hello.token.is_some() {
            self.call_sensitive("handshake", hello).await?
        } else {
            self.call("handshake", &hello).await?
        };
        cookie_agent_protocol::negotiate_version(
            cookie_agent_protocol::CLIENT_PROTOCOL_VERSION,
            &raw,
        )
        .map_err(|refusal| ClientError::Rpc(refusal.to_rpc_error()))?;
        let hello: ServerHello = serde_json::from_value(raw)?;
        *self.origin.lock().expect("client origin lock") = Some(hello.origin.clone());
        *self.daemon_version.lock().expect("daemon version lock") = Some(hello.protocol_version);
        *self
            .default_permission_mode
            .lock()
            .expect("default permission mode lock") = hello.default_permission_mode;
        Ok(hello)
    }

    /// The mode a new session tree starts in when `session.create` names
    /// none: the daemon's `[approval] default_mode` once the handshake
    /// said it, else the protocol's default.
    #[must_use]
    pub fn default_permission_mode(&self) -> cookie_agent_protocol::PermissionMode {
        self.default_permission_mode
            .lock()
            .expect("default permission mode lock")
            .unwrap_or_default()
    }

    /// The daemon's client protocol version, once the handshake has
    /// completed.
    #[must_use]
    pub fn daemon_version(&self) -> Option<cookie_agent_protocol::SemVer> {
        *self.daemon_version.lock().expect("daemon version lock")
    }

    /// How sessions subscribed from now on read their history.
    pub fn use_history(&self, reading: HistoryReading) {
        self.history.store(reading.code(), Ordering::Relaxed);
    }

    /// How replays read history now.
    #[must_use]
    pub fn history_reading(&self) -> HistoryReading {
        HistoryReading::of_code(self.history.load(Ordering::Relaxed))
    }

    /// The origin the daemon stamps on events this connection causes, once
    /// the handshake has completed.
    #[must_use]
    pub fn origin(&self) -> Option<EventOrigin> {
        self.origin.lock().expect("client origin lock").clone()
    }

    /// Take the sole live and replay delivery receiver. It never
    /// backpressures the connection task.
    #[must_use]
    pub fn subscribe_deliveries(&self) -> Option<mpsc::UnboundedReceiver<ClientDelivery>> {
        self.deliveries
            .lock()
            .expect("delivery receiver lock")
            .take()
    }

    /// End the connection and fail outstanding calls with [`ClientError::Closed`].
    pub fn shutdown(&self) {
        self.shutdown.0.cancel();
    }

    pub async fn create_session(
        &self,
        params: SessionCreateParams,
    ) -> Result<SessionCreateResult, ClientError> {
        self.call("session.create", &params).await
    }

    pub async fn list_sessions(
        &self,
        params: SessionListParams,
    ) -> Result<SessionListResult, ClientError> {
        self.call("session.list", &params).await
    }

    pub async fn get_session(
        &self,
        params: SessionGetParams,
    ) -> Result<SessionGetResult, ClientError> {
        self.call("session.get", &params).await
    }

    pub async fn get_session_goal(
        &self,
        params: SessionGoalGetParams,
    ) -> Result<SessionGoalGetResult, ClientError> {
        self.call(cookie_agent_protocol::SESSION_GOAL_GET_METHOD, &params)
            .await
    }

    pub async fn set_session_goal(
        &self,
        params: SessionGoalSetParams,
    ) -> Result<SessionGoalSetResult, ClientError> {
        self.call(cookie_agent_protocol::SESSION_GOAL_SET_METHOD, &params)
            .await
    }

    pub async fn change_session_goal_lifecycle(
        &self,
        params: SessionGoalLifecycleParams,
    ) -> Result<SessionGoalLifecycleResult, ClientError> {
        self.call(
            cookie_agent_protocol::SESSION_GOAL_LIFECYCLE_METHOD,
            &params,
        )
        .await
    }

    pub async fn session_usage(
        &self,
        params: SessionUsageParams,
    ) -> Result<SessionUsageResult, ClientError> {
        self.call("session.usage", &params).await
    }

    pub async fn session_tree(
        &self,
        params: SessionTreeParams,
    ) -> Result<SessionTreeResult, ClientError> {
        self.call("session.tree", &params).await
    }

    pub async fn resume_session(
        &self,
        params: SessionResumeParams,
    ) -> Result<SessionResumeResult, ClientError> {
        self.call("session.resume", &params).await
    }

    pub async fn rename_session(
        &self,
        params: SessionRenameParams,
    ) -> Result<SessionRenameResult, ClientError> {
        self.call("session.rename", &params).await
    }

    pub async fn set_permission_mode(
        &self,
        params: SessionSetPermissionModeParams,
    ) -> Result<SessionSetPermissionModeResult, ClientError> {
        self.call("session.permission.set_mode", &params).await
    }

    pub async fn get_session_permissions(
        &self,
        params: SessionPermissionGetParams,
    ) -> Result<SessionPermissionGetResult, ClientError> {
        self.call("session.permission.get", &params).await
    }

    /// `session.tools.get`: a session's tool groups and skills.
    pub async fn get_session_tools(
        &self,
        params: cookie_agent_protocol::SessionToolsGetParams,
    ) -> Result<cookie_agent_protocol::SessionToolsGetResult, ClientError> {
        self.call(cookie_agent_protocol::SESSION_TOOLS_GET_METHOD, &params)
            .await
    }

    /// `runtime.groups`: what a runtime capability brings at a workspace.
    pub async fn runtime_groups(
        &self,
        params: cookie_agent_protocol::RuntimeGroupsParams,
    ) -> Result<cookie_agent_protocol::RuntimeGroupsResult, ClientError> {
        self.call(cookie_agent_protocol::RUNTIME_GROUPS_METHOD, &params)
            .await
    }

    /// `session.tools.set`: replaces a session's tool group and skill
    /// choices.
    pub async fn set_session_tools(
        &self,
        params: cookie_agent_protocol::SessionToolsSetParams,
    ) -> Result<cookie_agent_protocol::SessionToolsGetResult, ClientError> {
        self.call(cookie_agent_protocol::SESSION_TOOLS_SET_METHOD, &params)
            .await
    }

    pub async fn set_session_permission_suggestions(
        &self,
        params: SessionPermissionSuggestionsSetParams,
    ) -> Result<SessionPermissionGetResult, ClientError> {
        self.call("session.permission.suggestions.set", &params)
            .await
    }

    pub async fn set_session_permission(
        &self,
        params: SessionPermissionSetParams,
    ) -> Result<SessionPermissionMutationResult, ClientError> {
        self.call("session.permission.set", &params).await
    }

    pub async fn clear_session_permission(
        &self,
        params: SessionPermissionClearParams,
    ) -> Result<SessionPermissionMutationResult, ClientError> {
        self.call("session.permission.clear", &params).await
    }

    pub async fn preview_session_permissions(
        &self,
        params: SessionPermissionPreviewParams,
    ) -> Result<SessionPermissionPreviewResult, ClientError> {
        self.call("session.permission.preview", &params).await
    }

    pub async fn list_skills(
        &self,
        params: SkillsListParams,
    ) -> Result<SkillsListResult, ClientError> {
        self.call("skill.list", &params).await
    }

    pub async fn get_skill(&self, params: SkillsGetParams) -> Result<SkillsGetResult, ClientError> {
        self.call("skill.read", &params).await
    }

    /// Refreshes the daemon's official skills now.
    pub async fn update_skills(
        &self,
    ) -> Result<cookie_agent_protocol::SkillsUpdateResult, ClientError> {
        self.call(
            cookie_agent_protocol::SKILL_UPDATE_METHOD,
            &cookie_agent_protocol::SkillsUpdateParams {},
        )
        .await
    }

    /// Refreshes the daemon's official agents now.
    pub async fn update_agents(
        &self,
    ) -> Result<cookie_agent_protocol::AgentsUpdateResult, ClientError> {
        self.call(
            cookie_agent_protocol::AGENT_UPDATE_METHOD,
            &cookie_agent_protocol::AgentsUpdateParams {},
        )
        .await
    }

    /// Every agent document with where it comes from.
    pub async fn agent_documents(
        &self,
        params: cookie_agent_protocol::AgentsDocumentsParams,
    ) -> Result<cookie_agent_protocol::AgentsDocumentsResult, ClientError> {
        self.call(cookie_agent_protocol::AGENT_DOCUMENTS_METHOD, &params)
            .await
    }

    /// Starts the user's document of an agent, inheriting the official one.
    pub async fn customize_agent(
        &self,
        params: cookie_agent_protocol::AgentDocumentParams,
    ) -> Result<cookie_agent_protocol::AgentDocumentResult, ClientError> {
        self.call(cookie_agent_protocol::AGENT_CUSTOMIZE_METHOD, &params)
            .await
    }

    /// Turns an agent on or off in the user's document.
    pub async fn set_agent_enabled(
        &self,
        params: cookie_agent_protocol::AgentsSetEnabledParams,
    ) -> Result<cookie_agent_protocol::AgentDocumentResult, ClientError> {
        self.call(cookie_agent_protocol::AGENT_SET_ENABLED_METHOD, &params)
            .await
    }

    /// Deletes the user's document of an agent.
    pub async fn reset_agent(
        &self,
        params: cookie_agent_protocol::AgentDocumentParams,
    ) -> Result<cookie_agent_protocol::AgentDocumentResult, ClientError> {
        self.call(cookie_agent_protocol::AGENT_RESET_METHOD, &params)
            .await
    }

    /// Copies an official agent whole into the user's documents.
    pub async fn replace_agent(
        &self,
        params: cookie_agent_protocol::AgentDocumentParams,
    ) -> Result<cookie_agent_protocol::AgentDocumentResult, ClientError> {
        self.call(cookie_agent_protocol::AGENT_REPLACE_METHOD, &params)
            .await
    }

    /// An agent document after every `inherit`, for reading.
    pub async fn resolved_agent(
        &self,
        params: cookie_agent_protocol::AgentsResolvedParams,
    ) -> Result<cookie_agent_protocol::AgentsResolvedResult, ClientError> {
        self.call(cookie_agent_protocol::AGENT_RESOLVED_METHOD, &params)
            .await
    }

    pub async fn compact_session(
        &self,
        params: SessionCompactParams,
    ) -> Result<SessionCompactResult, ClientError> {
        self.call("session.compact", &params).await
    }

    pub async fn revert_session(
        &self,
        params: SessionRevertParams,
    ) -> Result<SessionRevertResult, ClientError> {
        self.call("session.revert", &params).await
    }

    /// Deletes a root session's whole tree.
    pub async fn delete_session(
        &self,
        params: cookie_agent_protocol::SessionDeleteParams,
    ) -> Result<cookie_agent_protocol::SessionDeleteResult, ClientError> {
        self.call(cookie_agent_protocol::SESSION_DELETE_METHOD, &params)
            .await
    }

    /// Archives a root session with its whole tree.
    pub async fn archive_session(
        &self,
        params: cookie_agent_protocol::SessionArchiveParams,
    ) -> Result<cookie_agent_protocol::SessionArchiveResult, ClientError> {
        self.call(cookie_agent_protocol::SESSION_ARCHIVE_METHOD, &params)
            .await
    }

    /// Brings back the archive that holds a session.
    pub async fn unarchive_session(
        &self,
        params: cookie_agent_protocol::SessionUnarchiveParams,
    ) -> Result<cookie_agent_protocol::SessionUnarchiveResult, ClientError> {
        self.call(cookie_agent_protocol::SESSION_UNARCHIVE_METHOD, &params)
            .await
    }

    pub async fn fork_session(
        &self,
        params: SessionForkParams,
    ) -> Result<SessionForkResult, ClientError> {
        self.call("session.fork", &params).await
    }

    pub async fn start_run(&self, params: RunStartParams) -> Result<RunStartResult, ClientError> {
        self.call("run.start", &params).await
    }

    /// Set the session's model selection for every client
    /// (`session.select_model`).
    pub async fn select_model(
        &self,
        params: cookie_agent_protocol::SessionSelectModelParams,
    ) -> Result<cookie_agent_protocol::SessionSelectModelResult, ClientError> {
        self.call(cookie_agent_protocol::SESSION_SELECT_MODEL_METHOD, &params)
            .await
    }

    /// Clear this held session's hold and send its pending producer
    /// messages (`session.held.resume`, client protocol 1.34.0).
    pub async fn resume_held_session(
        &self,
        params: cookie_agent_protocol::SessionHeldResumeParams,
    ) -> Result<cookie_agent_protocol::SessionHeldResumeResult, ClientError> {
        self.call(cookie_agent_protocol::SESSION_HELD_RESUME_METHOD, &params)
            .await
    }

    /// Dismiss this session's waiting restart notice
    /// (`session.queue.dismiss`, client protocol 3.0.0).
    pub async fn dismiss_queue_item(
        &self,
        params: cookie_agent_protocol::SessionQueueDismissParams,
    ) -> Result<cookie_agent_protocol::SessionQueueDismissResult, ClientError> {
        self.call(cookie_agent_protocol::SESSION_QUEUE_DISMISS_METHOD, &params)
            .await
    }

    /// One waiting producer message's full content (`session.queue.read`,
    /// client protocol 3.1.0).
    pub async fn read_queue_item(
        &self,
        params: cookie_agent_protocol::SessionQueueReadParams,
    ) -> Result<cookie_agent_protocol::SessionQueueReadResult, ClientError> {
        known_outcome(
            cookie_agent_protocol::SESSION_QUEUE_READ_METHOD,
            self.call(cookie_agent_protocol::SESSION_QUEUE_READ_METHOD, &params)
                .await?,
        )
    }

    /// Cancel this session's running manual compaction
    /// (`session.compact.cancel`).
    pub async fn cancel_compaction(
        &self,
        params: cookie_agent_protocol::SessionCompactCancelParams,
    ) -> Result<cookie_agent_protocol::SessionCompactCancelResult, ClientError> {
        self.call(
            cookie_agent_protocol::SESSION_COMPACT_CANCEL_METHOD,
            &params,
        )
        .await
    }

    /// Start a run, steer the running one, or queue behind it, decided
    /// atomically by the daemon (`session.submit_input`).
    pub async fn submit_input(
        &self,
        params: cookie_agent_protocol::SessionSubmitInputParams,
    ) -> Result<cookie_agent_protocol::SessionSubmitInputResult, ClientError> {
        known_outcome(
            cookie_agent_protocol::SESSION_SUBMIT_INPUT_METHOD,
            self.call(cookie_agent_protocol::SESSION_SUBMIT_INPUT_METHOD, &params)
                .await?,
        )
    }

    /// Take back one of this client's pending or queued inputs
    /// (`session.recall_input`).
    pub async fn recall_input(
        &self,
        params: cookie_agent_protocol::SessionRecallInputParams,
    ) -> Result<cookie_agent_protocol::SessionRecallInputResult, ClientError> {
        known_outcome(
            cookie_agent_protocol::SESSION_RECALL_INPUT_METHOD,
            self.call(cookie_agent_protocol::SESSION_RECALL_INPUT_METHOD, &params)
                .await?,
        )
    }

    /// Start an upload into a session tree's store (`artifact.upload.begin`).
    pub async fn begin_upload(
        &self,
        params: cookie_agent_protocol::ArtifactUploadBeginParams,
    ) -> Result<cookie_agent_protocol::ArtifactUploadBeginResult, ClientError> {
        self.call(cookie_agent_protocol::ARTIFACT_UPLOAD_BEGIN_METHOD, &params)
            .await
    }

    /// Send an upload's next chunk (`artifact.upload.chunk`).
    pub async fn upload_chunk(
        &self,
        params: cookie_agent_protocol::ArtifactUploadChunkParams,
    ) -> Result<cookie_agent_protocol::ArtifactUploadChunkResult, ClientError> {
        self.call(cookie_agent_protocol::ARTIFACT_UPLOAD_CHUNK_METHOD, &params)
            .await
    }

    /// Store a complete upload (`artifact.upload.finish`).
    pub async fn finish_upload(
        &self,
        params: cookie_agent_protocol::ArtifactUploadFinishParams,
    ) -> Result<cookie_agent_protocol::ArtifactUploadFinishResult, ClientError> {
        self.call(
            cookie_agent_protocol::ARTIFACT_UPLOAD_FINISH_METHOD,
            &params,
        )
        .await
    }

    /// Begin a voice recording to transcribe (`speech.transcribe.begin`).
    pub async fn begin_transcription(
        &self,
        params: cookie_agent_protocol::SpeechTranscribeBeginParams,
    ) -> Result<cookie_agent_protocol::SpeechTranscribeBeginResult, ClientError> {
        self.call(
            cookie_agent_protocol::SPEECH_TRANSCRIBE_BEGIN_METHOD,
            &params,
        )
        .await
    }

    /// Send a recording's next chunk (`speech.transcribe.chunk`).
    pub async fn transcription_chunk(
        &self,
        params: cookie_agent_protocol::SpeechTranscribeChunkParams,
    ) -> Result<cookie_agent_protocol::SpeechTranscribeChunkResult, ClientError> {
        self.call(
            cookie_agent_protocol::SPEECH_TRANSCRIBE_CHUNK_METHOD,
            &params,
        )
        .await
    }

    /// Transcribe a complete recording (`speech.transcribe.finish`); it
    /// answers once a backend has, however long that takes.
    pub async fn finish_transcription(
        &self,
        params: cookie_agent_protocol::SpeechTranscribeFinishParams,
    ) -> Result<cookie_agent_protocol::SpeechTranscribeFinishResult, ClientError> {
        self.call(
            cookie_agent_protocol::SPEECH_TRANSCRIBE_FINISH_METHOD,
            &params,
        )
        .await
    }

    /// Drop a recording, or abandon its transcription
    /// (`speech.transcribe.cancel`).
    pub async fn cancel_transcription(
        &self,
        params: cookie_agent_protocol::SpeechTranscribeCancelParams,
    ) -> Result<cookie_agent_protocol::SpeechTranscribeCancelResult, ClientError> {
        self.call(
            cookie_agent_protocol::SPEECH_TRANSCRIBE_CANCEL_METHOD,
            &params,
        )
        .await
    }

    /// Drop an upload in progress (`artifact.upload.cancel`).
    pub async fn cancel_upload(
        &self,
        params: cookie_agent_protocol::ArtifactUploadCancelParams,
    ) -> Result<cookie_agent_protocol::ArtifactUploadCancelResult, ClientError> {
        self.call(
            cookie_agent_protocol::ARTIFACT_UPLOAD_CANCEL_METHOD,
            &params,
        )
        .await
    }

    /// A store's assets, newest first (`asset.list`, client protocol
    /// 1.67.0).
    pub async fn list_assets(
        &self,
        store: cookie_agent_protocol::AssetStore,
    ) -> Result<cookie_agent_protocol::AssetsListResult, ClientError> {
        self.call(
            cookie_agent_protocol::ASSET_LIST_METHOD,
            &cookie_agent_protocol::AssetsListParams { store },
        )
        .await
    }

    /// The assets of many stores, newest first (`asset.search`, client
    /// protocol 1.71.0).
    pub async fn search_assets(
        &self,
        params: cookie_agent_protocol::AssetsSearchParams,
    ) -> Result<cookie_agent_protocol::AssetsSearchResult, ClientError> {
        self.call(cookie_agent_protocol::ASSET_SEARCH_METHOD, &params)
            .await
    }

    /// Answers an attachment waiting for the user (`attachment.decide`,
    /// client protocol 1.73.0).
    pub async fn decide_attachment(
        &self,
        params: cookie_agent_protocol::AttachmentDecideParams,
    ) -> Result<cookie_agent_protocol::AttachmentDecideResult, ClientError> {
        self.call(cookie_agent_protocol::ATTACHMENT_DECIDE_METHOD, &params)
            .await
    }

    /// Makes an asset of an attachment (`attachment.save_asset`, client
    /// protocol 1.73.0).
    pub async fn save_attachment_asset(
        &self,
        params: cookie_agent_protocol::AttachmentSaveAssetParams,
    ) -> Result<cookie_agent_protocol::AttachmentSaveAssetResult, ClientError> {
        self.call(cookie_agent_protocol::ATTACHMENT_SAVE_ASSET_METHOD, &params)
            .await
    }

    /// One asset as it is now (`asset.get`).
    pub async fn get_asset(
        &self,
        store: cookie_agent_protocol::AssetStore,
        asset: cookie_agent_protocol::AssetId,
    ) -> Result<cookie_agent_protocol::AssetGetResult, ClientError> {
        self.call(
            cookie_agent_protocol::ASSET_GET_METHOD,
            &cookie_agent_protocol::AssetGetParams { store, asset },
        )
        .await
    }

    /// Read a range of an asset's current content (`asset.read`).
    pub async fn read_asset(
        &self,
        params: cookie_agent_protocol::AssetReadParams,
    ) -> Result<cookie_agent_protocol::AssetReadResult, ClientError> {
        self.call(cookie_agent_protocol::ASSET_READ_METHOD, &params)
            .await
    }

    /// The files of a folder asset's current content (`asset.manifest`,
    /// client protocol 1.104.0).
    pub async fn asset_manifest(
        &self,
        params: cookie_agent_protocol::AssetManifestParams,
    ) -> Result<cookie_agent_protocol::FolderManifestResult, ClientError> {
        self.call(cookie_agent_protocol::ASSET_MANIFEST_METHOD, &params)
            .await
    }

    /// A small picture of an asset's current content (`asset.thumbnail`,
    /// client protocol 1.93.0).
    pub async fn asset_thumbnail(
        &self,
        params: cookie_agent_protocol::AssetThumbnailParams,
    ) -> Result<cookie_agent_protocol::AssetThumbnailResult, ClientError> {
        self.call(cookie_agent_protocol::ASSET_THUMBNAIL_METHOD, &params)
            .await
    }

    /// Give an asset a new title (`asset.rename`).
    pub async fn rename_asset(
        &self,
        params: cookie_agent_protocol::AssetRenameParams,
    ) -> Result<cookie_agent_protocol::AssetRenameResult, ClientError> {
        self.call(cookie_agent_protocol::ASSET_RENAME_METHOD, &params)
            .await
    }

    /// Delete an asset (`asset.delete`).
    pub async fn delete_asset(
        &self,
        store: cookie_agent_protocol::AssetStore,
        asset: cookie_agent_protocol::AssetId,
    ) -> Result<cookie_agent_protocol::AssetDeleteResult, ClientError> {
        self.call(
            cookie_agent_protocol::ASSET_DELETE_METHOD,
            &cookie_agent_protocol::AssetDeleteParams { store, asset },
        )
        .await
    }

    pub async fn update_status(
        &self,
    ) -> Result<cookie_agent_protocol::UpdateStatusResult, ClientError> {
        self.call(
            cookie_agent_protocol::UPDATE_STATUS_METHOD,
            &cookie_agent_protocol::UpdateStatusParams {},
        )
        .await
    }

    pub async fn install_update(
        &self,
        tag: String,
    ) -> Result<cookie_agent_protocol::UpdateStatusResult, ClientError> {
        self.call(
            cookie_agent_protocol::UPDATE_INSTALL_METHOD,
            &cookie_agent_protocol::UpdateInstallParams { tag },
        )
        .await
    }

    /// Whether the star card shows (`star.status`, client protocol
    /// 1.106.0).
    pub async fn star_status(
        &self,
    ) -> Result<cookie_agent_protocol::StarStatusResult, ClientError> {
        self.call(
            cookie_agent_protocol::STAR_STATUS_METHOD,
            &cookie_agent_protocol::StarStatusParams {},
        )
        .await
    }

    /// Records what the user did with the star card (`star.answer`, client
    /// protocol 1.106.0).
    pub async fn star_answer(
        &self,
        answer: cookie_agent_protocol::StarAnswer,
    ) -> Result<cookie_agent_protocol::StarAnswerResult, ClientError> {
        self.call(
            cookie_agent_protocol::STAR_ANSWER_METHOD,
            &cookie_agent_protocol::StarAnswerParams { answer },
        )
        .await
    }

    /// List the share links (`share.list`).
    pub async fn list_shares(
        &self,
        params: cookie_agent_protocol::SharesListParams,
    ) -> Result<cookie_agent_protocol::SharesListResult, ClientError> {
        self.call(cookie_agent_protocol::SHARE_LIST_METHOD, &params)
            .await
    }

    /// Make a share link (`share.create`).
    pub async fn create_share(
        &self,
        params: cookie_agent_protocol::ShareCreateParams,
    ) -> Result<cookie_agent_protocol::ShareCreateResult, ClientError> {
        self.call(cookie_agent_protocol::SHARE_CREATE_METHOD, &params)
            .await
    }

    /// Change a share link (`share.update`).
    pub async fn update_share(
        &self,
        params: cookie_agent_protocol::ShareUpdateParams,
    ) -> Result<cookie_agent_protocol::ShareUpdateResult, ClientError> {
        self.call(cookie_agent_protocol::SHARE_UPDATE_METHOD, &params)
            .await
    }

    /// Revoke a share link (`share.revoke`).
    pub async fn revoke_share(
        &self,
        id: cookie_agent_protocol::ShareId,
    ) -> Result<cookie_agent_protocol::ShareRevokeResult, ClientError> {
        self.call(
            cookie_agent_protocol::SHARE_REVOKE_METHOD,
            &cookie_agent_protocol::ShareRevokeParams { share: id },
        )
        .await
    }

    /// Revoke every share link (`share.revoke_all`).
    pub async fn revoke_all_shares(
        &self,
    ) -> Result<cookie_agent_protocol::SharesRevokeAllResult, ClientError> {
        self.call(
            cookie_agent_protocol::SHARE_REVOKE_ALL_METHOD,
            &cookie_agent_protocol::SharesRevokeAllParams {},
        )
        .await
    }

    /// Read a range of an artifact of a session's tree (`artifact.read`).
    pub async fn read_artifact(
        &self,
        params: cookie_agent_protocol::ArtifactReadParams,
    ) -> Result<cookie_agent_protocol::ArtifactReadResult, ClientError> {
        self.call(cookie_agent_protocol::ARTIFACT_READ_METHOD, &params)
            .await
    }

    /// One folder's entries on a machine (`file.list`, client protocol
    /// 1.112.0).
    pub async fn files_list(
        &self,
        params: cookie_agent_protocol::FilesListParams,
    ) -> Result<cookie_agent_protocol::FilesListResult, ClientError> {
        self.call(cookie_agent_protocol::FILE_LIST_METHOD, &params)
            .await
    }

    /// Bytes of a file on a machine (`file.read`).
    pub async fn files_read(
        &self,
        params: cookie_agent_protocol::FilesReadParams,
    ) -> Result<cookie_agent_protocol::FilesReadResult, ClientError> {
        self.call(cookie_agent_protocol::FILE_READ_METHOD, &params)
            .await
    }

    /// Where files of a machine are served over HTTP (`file.urls`).
    pub async fn files_urls(
        &self,
        params: cookie_agent_protocol::FilesUrlsParams,
    ) -> Result<cookie_agent_protocol::FilesUrlsResult, ClientError> {
        self.call(cookie_agent_protocol::FILE_URLS_METHOD, &params)
            .await
    }

    /// Makes a folder on a machine (`file.mkdir`).
    pub async fn files_mkdir(
        &self,
        params: cookie_agent_protocol::FilesMkdirParams,
    ) -> Result<cookie_agent_protocol::FilesMkdirResult, ClientError> {
        self.call(cookie_agent_protocol::FILE_MKDIR_METHOD, &params)
            .await
    }

    /// Saves a file or folder of a machine as an asset
    /// (`file.save_asset`, client protocol 1.113.0).
    pub async fn files_save_asset(
        &self,
        params: cookie_agent_protocol::FilesSaveAssetParams,
    ) -> Result<cookie_agent_protocol::FilesSaveAssetResult, ClientError> {
        self.call(cookie_agent_protocol::FILE_SAVE_ASSET_METHOD, &params)
            .await
    }

    /// Writes a whole file on a machine (`file.write`, client protocol 1.114.0).
    pub async fn files_write(
        &self,
        params: cookie_agent_protocol::FilesWriteParams,
    ) -> Result<cookie_agent_protocol::FilesWriteResult, ClientError> {
        self.call(cookie_agent_protocol::FILE_WRITE_METHOD, &params)
            .await
    }

    /// Renames a file or folder on a machine (`file.rename`).
    pub async fn files_rename(
        &self,
        params: cookie_agent_protocol::FilesRenameParams,
    ) -> Result<cookie_agent_protocol::FilesRenameResult, ClientError> {
        self.call(cookie_agent_protocol::FILE_RENAME_METHOD, &params)
            .await
    }

    /// Removes files and folders on a machine permanently (`file.delete`).
    pub async fn files_remove(
        &self,
        params: cookie_agent_protocol::FilesRemoveParams,
    ) -> Result<cookie_agent_protocol::FilesRemoveResult, ClientError> {
        self.call(cookie_agent_protocol::FILE_DELETE_METHOD, &params)
            .await
    }

    /// Copies files and folders into a folder, maybe on another machine (`file.copy`, client protocol 1.115.0).
    pub async fn files_copy(
        &self,
        params: cookie_agent_protocol::FilesCopyParams,
    ) -> Result<cookie_agent_protocol::FilesOpResult, ClientError> {
        self.call(cookie_agent_protocol::FILE_COPY_METHOD, &params)
            .await
    }

    /// Moves files and folders into a folder (`file.move`).
    pub async fn files_move(
        &self,
        params: cookie_agent_protocol::FilesCopyParams,
    ) -> Result<cookie_agent_protocol::FilesOpResult, ClientError> {
        self.call(cookie_agent_protocol::FILE_MOVE_METHOD, &params)
            .await
    }

    /// Starts an upload of files into a folder (`file.upload.begin`).
    pub async fn files_upload_begin(
        &self,
        params: cookie_agent_protocol::FilesUploadBeginParams,
    ) -> Result<cookie_agent_protocol::FilesUploadBeginResult, ClientError> {
        self.call(cookie_agent_protocol::FILE_UPLOAD_BEGIN_METHOD, &params)
            .await
    }

    /// An uploaded item's next bytes (`file.upload.chunk`).
    pub async fn files_upload_chunk(
        &self,
        params: cookie_agent_protocol::FilesUploadChunkParams,
    ) -> Result<cookie_agent_protocol::FilesAck, ClientError> {
        self.call(cookie_agent_protocol::FILE_UPLOAD_CHUNK_METHOD, &params)
            .await
    }

    /// Puts an uploaded item in place (`file.upload.finish`).
    pub async fn files_upload_finish(
        &self,
        params: cookie_agent_protocol::FilesUploadFinishParams,
    ) -> Result<cookie_agent_protocol::FilesUploadItemResult, ClientError> {
        self.call(cookie_agent_protocol::FILE_UPLOAD_FINISH_METHOD, &params)
            .await
    }

    /// Answers the conflict an operation waits on (`file.op.resolve`).
    pub async fn files_op_resolve(
        &self,
        params: cookie_agent_protocol::FilesOpResolveParams,
    ) -> Result<cookie_agent_protocol::FilesAck, ClientError> {
        self.call(cookie_agent_protocol::FILE_OP_RESOLVE_METHOD, &params)
            .await
    }

    /// Stops an operation (`file.op.cancel`).
    pub async fn files_op_cancel(
        &self,
        params: cookie_agent_protocol::FilesOpRef,
    ) -> Result<cookie_agent_protocol::FilesAck, ClientError> {
        self.call(cookie_agent_protocol::FILE_OP_CANCEL_METHOD, &params)
            .await
    }

    /// The operations running and those that ended lately (`file.op.list`).
    pub async fn files_ops(
        &self,
        params: cookie_agent_protocol::FilesOpsParams,
    ) -> Result<cookie_agent_protocol::FilesOpsResult, ClientError> {
        self.call(cookie_agent_protocol::FILE_OP_LIST_METHOD, &params)
            .await
    }

    /// Where artifacts and assets are served over HTTP (`content.urls`,
    /// client protocol 1.108.0).
    pub async fn content_urls(
        &self,
        params: cookie_agent_protocol::ContentUrlsParams,
    ) -> Result<cookie_agent_protocol::ContentUrlsResult, ClientError> {
        self.call(cookie_agent_protocol::CONTENT_URLS_METHOD, &params)
            .await
    }

    /// The files of a folder artifact of a session's tree
    /// (`artifact.manifest`, client protocol 1.104.0).
    pub async fn artifact_manifest(
        &self,
        params: cookie_agent_protocol::ArtifactManifestParams,
    ) -> Result<cookie_agent_protocol::FolderManifestResult, ClientError> {
        self.call(cookie_agent_protocol::ARTIFACT_MANIFEST_METHOD, &params)
            .await
    }

    /// A small picture of an artifact of a session's tree
    /// (`artifact.thumbnail`, client protocol 1.105.0).
    pub async fn artifact_thumbnail(
        &self,
        params: cookie_agent_protocol::ArtifactThumbnailParams,
    ) -> Result<cookie_agent_protocol::AssetThumbnailResult, ClientError> {
        self.call(cookie_agent_protocol::ARTIFACT_THUMBNAIL_METHOD, &params)
            .await
    }

    /// What a message would give its model of each of a draft's files
    /// (`attachment.delivery`, client protocol 1.105.0).
    pub async fn attachment_delivery(
        &self,
        params: cookie_agent_protocol::AttachmentDeliveryParams,
    ) -> Result<cookie_agent_protocol::AttachmentDeliveryResult, ClientError> {
        self.call(cookie_agent_protocol::ATTACHMENT_DELIVERY_METHOD, &params)
            .await
    }

    /// Older history of a session, newest first (`event.page`).
    pub async fn events_page(
        &self,
        params: cookie_agent_protocol::EventsPageParams,
    ) -> Result<EventsPage, ClientError> {
        #[derive(Deserialize)]
        struct Wire {
            events: Vec<Box<RawValue>>,
            #[serde(default)]
            header: Vec<Box<RawValue>>,
            older_cursor: Option<u64>,
            #[serde(default)]
            cut: Vec<cookie_agent_protocol::CutOutput>,
            #[serde(default)]
            spans: Vec<cookie_agent_protocol::OutputSpan>,
        }
        let wire: Wire = self
            .call(cookie_agent_protocol::EVENT_PAGE_METHOD, &params)
            .await?;
        Ok(EventsPage {
            events: wire
                .events
                .iter()
                .filter_map(|event| read_event(event, &wire.spans).ok())
                .collect(),
            header: read_known(&wire.header),
            header_kind: params.header,
            older_cursor: wire.older_cursor,
            cut: wire.cut,
        })
    }

    /// One stored event, whole (`event.read`, client protocol 1.59.0): what
    /// a cut tool result holds. `None` when the log holds no event at `seq`
    /// or this build cannot read it.
    pub async fn read_event(
        &self,
        params: cookie_agent_protocol::EventReadParams,
    ) -> Result<Option<cookie_agent_protocol::StoredEvent>, ClientError> {
        #[derive(Deserialize)]
        struct Wire {
            event: Option<Box<RawValue>>,
        }
        let wire: Wire = self
            .call(cookie_agent_protocol::EVENT_READ_METHOD, &params)
            .await?;
        Ok(wire.event.and_then(|event| read_known(&[event]).pop()))
    }

    pub async fn cancel_run(
        &self,
        params: RunCancelParams,
    ) -> Result<RunCancelResult, ClientError> {
        self.call("run.cancel", &params).await
    }

    pub async fn respond_approval(
        &self,
        params: ApprovalRespondParams,
    ) -> Result<ApprovalRespondResult, ClientError> {
        self.call("approval.respond", &params).await
    }

    pub async fn list_approvals(
        &self,
        params: ApprovalListParams,
    ) -> Result<ApprovalListResult, ClientError> {
        self.call("approval.list", &params).await
    }

    /// Answers question `params.elicitation_id` an agent asked the user.
    pub async fn respond_elicitation(
        &self,
        params: cookie_agent_protocol::ElicitationRespondParams,
    ) -> Result<cookie_agent_protocol::ElicitationRespondResult, ClientError> {
        self.call(cookie_agent_protocol::ELICITATION_RESPOND_METHOD, &params)
            .await
    }

    pub async fn begin_mcp_auth(
        &self,
        params: McpAuthBeginParams,
    ) -> Result<McpAuthBeginResult, ClientError> {
        self.call("mcp.auth.begin", &params).await
    }

    pub async fn complete_mcp_auth(
        &self,
        params: McpAuthCompleteParams,
    ) -> Result<McpAuthCompleteResult, ClientError> {
        self.call("mcp.auth.complete", &params).await
    }

    pub async fn cancel_mcp_auth(
        &self,
        params: McpAuthCancelParams,
    ) -> Result<McpAuthCancelResult, ClientError> {
        self.call("mcp.auth.cancel", &params).await
    }

    /// Starts a provider's interactive sign-in (client protocol 1.49.0).
    pub async fn begin_provider_auth(
        &self,
        params: cookie_agent_protocol::ProviderAuthBeginParams,
    ) -> Result<cookie_agent_protocol::ProviderAuthBeginResult, ClientError> {
        self.call(cookie_agent_protocol::PROVIDER_AUTH_BEGIN_METHOD, &params)
            .await
    }

    /// Finishes a provider's sign-in with the address the browser landed on.
    pub async fn complete_provider_auth(
        &self,
        params: cookie_agent_protocol::ProviderAuthCompleteParams,
    ) -> Result<cookie_agent_protocol::ProviderAuthCompleteResult, ClientError> {
        self.call(
            cookie_agent_protocol::PROVIDER_AUTH_COMPLETE_METHOD,
            &params,
        )
        .await
    }

    /// Drops a provider's sign-in in progress.
    pub async fn cancel_provider_auth(
        &self,
        params: cookie_agent_protocol::ProviderAuthCancelParams,
    ) -> Result<cookie_agent_protocol::ProviderAuthCancelResult, ClientError> {
        self.call(cookie_agent_protocol::PROVIDER_AUTH_CANCEL_METHOD, &params)
            .await
    }

    /// Attaches a runtime to a session with no active run.
    pub async fn attach_runtime(
        &self,
        params: cookie_agent_protocol::SessionRuntimeAttachParams,
    ) -> Result<cookie_agent_protocol::SessionRuntimeAttachResult, ClientError> {
        self.call(
            cookie_agent_protocol::SESSION_RUNTIME_ATTACH_METHOD,
            &params,
        )
        .await
    }

    /// Detaches a runtime from a session with no active run.
    pub async fn detach_runtime(
        &self,
        params: cookie_agent_protocol::SessionRuntimeDetachParams,
    ) -> Result<cookie_agent_protocol::SessionRuntimeDetachResult, ClientError> {
        self.call(
            cookie_agent_protocol::SESSION_RUNTIME_DETACH_METHOD,
            &params,
        )
        .await
    }

    /// Lists runtime templates and the instances the daemon started.
    /// Moves an executing call to the background.
    pub async fn background_tool(
        &self,
        params: cookie_agent_protocol::RunToolBackgroundParams,
    ) -> Result<cookie_agent_protocol::RunToolBackgroundResult, ClientError> {
        self.call(cookie_agent_protocol::RUN_TOOL_BACKGROUND_METHOD, &params)
            .await
    }

    pub async fn list_background(
        &self,
        session_id: SessionId,
    ) -> Result<cookie_agent_protocol::SessionBackgroundListResult, ClientError> {
        self.call(
            cookie_agent_protocol::SESSION_BACKGROUND_LIST_METHOD,
            &cookie_agent_protocol::SessionBackgroundListParams {
                session: session_id,
            },
        )
        .await
    }

    /// Stops a background call as the user.
    pub async fn stop_background(
        &self,
        session_id: SessionId,
        job: String,
    ) -> Result<cookie_agent_protocol::SessionBackgroundStopResult, ClientError> {
        self.call(
            cookie_agent_protocol::SESSION_BACKGROUND_STOP_METHOD,
            &cookie_agent_protocol::SessionBackgroundStopParams {
                session: session_id,
                job,
            },
        )
        .await
    }

    /// Stops following an ACP agent's own background command `job` as the
    /// user; it ends nothing.
    pub async fn forget_background(
        &self,
        session_id: SessionId,
        job: String,
    ) -> Result<cookie_agent_protocol::SessionBackgroundForgetResult, ClientError> {
        self.call(
            cookie_agent_protocol::SESSION_BACKGROUND_DELETE_METHOD,
            &cookie_agent_protocol::SessionBackgroundForgetParams {
                session: session_id,
                job,
            },
        )
        .await
    }

    pub async fn list_runtimes(
        &self,
    ) -> Result<cookie_agent_protocol::RuntimesListResult, ClientError> {
        self.call(
            cookie_agent_protocol::RUNTIME_LIST_METHOD,
            &cookie_agent_protocol::RuntimesListParams {},
        )
        .await
    }

    /// The runtimes `session_id` works on, which a guest reads in place of
    /// [`Self::list_runtimes`].
    pub async fn list_session_runtimes(
        &self,
        session_id: cookie_agent_protocol::SessionId,
    ) -> Result<cookie_agent_protocol::RuntimesListResult, ClientError> {
        self.call(
            cookie_agent_protocol::SESSION_RUNTIME_LIST_METHOD,
            &cookie_agent_protocol::SessionRuntimesListParams {
                session: session_id,
            },
        )
        .await
    }

    /// Retries a runtime instance now, such as one that failed.
    pub async fn reconnect_runtime(
        &self,
        params: cookie_agent_protocol::RuntimesReconnectParams,
    ) -> Result<cookie_agent_protocol::RuntimesReconnectResult, ClientError> {
        self.call(cookie_agent_protocol::RUNTIME_RECONNECT_METHOD, &params)
            .await
    }

    /// Connects a runtime the daemon starts, to try that it starts (client
    /// protocol 1.55.0).
    pub async fn connect_runtime(
        &self,
        params: cookie_agent_protocol::RuntimesConnectParams,
    ) -> Result<cookie_agent_protocol::RuntimesConnectResult, ClientError> {
        self.call(cookie_agent_protocol::RUNTIME_CONNECT_METHOD, &params)
            .await
    }

    /// Disconnects a runtime the daemon starts; refused while a run or
    /// background call uses it (client protocol 1.55.0).
    pub async fn disconnect_runtime(
        &self,
        params: cookie_agent_protocol::RuntimesConnectParams,
    ) -> Result<cookie_agent_protocol::RuntimesConnectResult, ClientError> {
        self.call(cookie_agent_protocol::RUNTIME_DISCONNECT_METHOD, &params)
            .await
    }

    /// A runtime's ACP agent declarations (client protocol 1.37.0).
    pub async fn list_runtime_agents(
        &self,
        params: cookie_agent_protocol::RuntimesAgentsListParams,
    ) -> Result<cookie_agent_protocol::RuntimesAgentsResult, ClientError> {
        self.call(cookie_agent_protocol::RUNTIME_AGENT_LIST_METHOD, &params)
            .await
    }

    /// Adds or replaces one of a runtime's ACP agent declarations.
    pub async fn set_runtime_agent(
        &self,
        params: cookie_agent_protocol::RuntimesAgentsSetParams,
    ) -> Result<cookie_agent_protocol::RuntimesAgentsResult, ClientError> {
        self.call(cookie_agent_protocol::RUNTIME_AGENT_SET_METHOD, &params)
            .await
    }

    /// Removes one of a runtime's ACP agent declarations.
    pub async fn remove_runtime_agent(
        &self,
        params: cookie_agent_protocol::RuntimesAgentsRemoveParams,
    ) -> Result<cookie_agent_protocol::RuntimesAgentsResult, ClientError> {
        self.call(cookie_agent_protocol::RUNTIME_AGENT_DELETE_METHOD, &params)
            .await
    }

    /// Renames one of a runtime's ACP agent declarations.
    pub async fn rename_runtime_agent(
        &self,
        params: cookie_agent_protocol::RuntimesAgentsRenameParams,
    ) -> Result<cookie_agent_protocol::RuntimesAgentsRenameResult, ClientError> {
        self.call(cookie_agent_protocol::RUNTIME_AGENT_RENAME_METHOD, &params)
            .await
    }

    /// Every machine of the daemon's machine registry.
    pub async fn list_machines(
        &self,
    ) -> Result<cookie_agent_protocol::MachinesListResult, ClientError> {
        self.call(
            cookie_agent_protocol::MACHINE_LIST_METHOD,
            &cookie_agent_protocol::MachinesListParams {},
        )
        .await
    }

    /// Renames `machine` to `name`; its memory folder moves with it.
    pub async fn rename_machine(
        &self,
        machine: cookie_agent_protocol::MachineName,
        name: cookie_agent_protocol::MachineName,
    ) -> Result<cookie_agent_protocol::MachinesListResult, ClientError> {
        self.call(
            cookie_agent_protocol::MACHINE_RENAME_METHOD,
            &cookie_agent_protocol::MachinesRenameParams { machine, name },
        )
        .await
    }

    /// Pins `runtime` to `machine`, created when the name is new.
    pub async fn assign_machine(
        &self,
        runtime: cookie_agent_protocol::RuntimeId,
        machine: cookie_agent_protocol::MachineName,
    ) -> Result<cookie_agent_protocol::MachinesListResult, ClientError> {
        self.call(
            cookie_agent_protocol::MACHINE_ASSIGN_METHOD,
            &cookie_agent_protocol::MachinesAssignParams { runtime, machine },
        )
        .await
    }

    /// Removes `runtime`'s pin.
    pub async fn unassign_machine(
        &self,
        runtime: cookie_agent_protocol::RuntimeId,
    ) -> Result<cookie_agent_protocol::MachinesListResult, ClientError> {
        self.call(
            cookie_agent_protocol::MACHINE_UNASSIGN_METHOD,
            &cookie_agent_protocol::MachinesUnassignParams { runtime },
        )
        .await
    }

    /// Merges `from` into `into`, memories included.
    pub async fn merge_machines(
        &self,
        from: cookie_agent_protocol::MachineName,
        into: cookie_agent_protocol::MachineName,
    ) -> Result<cookie_agent_protocol::MachinesListResult, ClientError> {
        self.call(
            cookie_agent_protocol::MACHINE_MERGE_METHOD,
            &cookie_agent_protocol::MachinesMergeParams { from, into },
        )
        .await
    }

    /// Removes `machine`, which has no connected runtimes and no memories.
    pub async fn forget_machine(
        &self,
        machine: cookie_agent_protocol::MachineName,
    ) -> Result<cookie_agent_protocol::MachinesListResult, ClientError> {
        self.call(
            cookie_agent_protocol::MACHINE_DELETE_METHOD,
            &cookie_agent_protocol::MachinesForgetParams { machine },
        )
        .await
    }

    /// Drops the record of `runtime`, which is not connected.
    pub async fn forget_machine_runtime(
        &self,
        runtime: cookie_agent_protocol::RuntimeId,
    ) -> Result<cookie_agent_protocol::MachinesListResult, ClientError> {
        self.call(
            cookie_agent_protocol::MACHINE_RUNTIME_DELETE_METHOD,
            &cookie_agent_protocol::MachinesForgetRuntimeParams { runtime },
        )
        .await
    }

    /// `machine.runtime_token`: the token runtimes that dial in present.
    pub async fn runtime_token(
        &self,
    ) -> Result<cookie_agent_protocol::MachinesRuntimeTokenResult, ClientError> {
        self.call(
            cookie_agent_protocol::MACHINE_RUNTIME_TOKEN_METHOD,
            &cookie_agent_protocol::MachinesRuntimeTokenParams {},
        )
        .await
    }

    /// The memory files `params` asks for, valid or not.
    pub async fn list_memory(
        &self,
        params: cookie_agent_protocol::MemoryListParams,
    ) -> Result<cookie_agent_protocol::MemoryListResult, ClientError> {
        self.call(cookie_agent_protocol::MEMORY_LIST_METHOD, &params)
            .await
    }

    /// One memory's whole text and revision.
    pub async fn read_memory(
        &self,
        url: impl Into<String>,
    ) -> Result<cookie_agent_protocol::MemoryReadResult, ClientError> {
        self.call(
            cookie_agent_protocol::MEMORY_READ_METHOD,
            &cookie_agent_protocol::MemoryReadParams { url: url.into() },
        )
        .await
    }

    /// Creates the memory `url` from `text` (`revision` absent), or replaces
    /// it at `revision`.
    pub async fn write_memory(
        &self,
        url: impl Into<String>,
        text: impl Into<String>,
        revision: Option<String>,
    ) -> Result<cookie_agent_protocol::MemoryWriteResult, ClientError> {
        self.call(
            cookie_agent_protocol::MEMORY_WRITE_METHOD,
            &cookie_agent_protocol::MemoryWriteParams {
                url: url.into(),
                text: text.into(),
                revision,
            },
        )
        .await
    }

    /// Deletes the memory `url` at `revision`.
    pub async fn delete_memory(
        &self,
        url: impl Into<String>,
        revision: impl Into<String>,
    ) -> Result<cookie_agent_protocol::MemoryDeleteResult, ClientError> {
        self.call(
            cookie_agent_protocol::MEMORY_DELETE_METHOD,
            &cookie_agent_protocol::MemoryDeleteParams {
                url: url.into(),
                revision: revision.into(),
            },
        )
        .await
    }

    /// Observed workspace usage over `params.days` UTC days, including today.
    pub async fn workspace_usage(
        &self,
        params: cookie_agent_protocol::WorkspaceUsageParams,
    ) -> Result<cookie_agent_protocol::WorkspaceUsageResult, ClientError> {
        self.call(cookie_agent_protocol::WORKSPACE_USAGE_METHOD, &params)
            .await
    }

    /// Every project, in name order.
    pub async fn list_projects(
        &self,
    ) -> Result<cookie_agent_protocol::ProjectsListResult, ClientError> {
        self.call(
            cookie_agent_protocol::PROJECT_LIST_METHOD,
            &cookie_agent_protocol::ProjectsListParams {},
        )
        .await
    }

    /// One project with its `AGENTS.md`.
    pub async fn get_project(
        &self,
        project: cookie_agent_protocol::ProjectId,
    ) -> Result<cookie_agent_protocol::ProjectGetResult, ClientError> {
        self.call(
            cookie_agent_protocol::PROJECT_GET_METHOD,
            &cookie_agent_protocol::ProjectGetParams { project },
        )
        .await
    }

    /// Creates a project.
    pub async fn create_project(
        &self,
        params: cookie_agent_protocol::ProjectCreateParams,
    ) -> Result<cookie_agent_protocol::ProjectResult, ClientError> {
        self.call(cookie_agent_protocol::PROJECT_CREATE_METHOD, &params)
            .await
    }

    /// Changes a project at the revision last read.
    pub async fn update_project(
        &self,
        params: cookie_agent_protocol::ProjectUpdateParams,
    ) -> Result<cookie_agent_protocol::ProjectResult, ClientError> {
        self.call(cookie_agent_protocol::PROJECT_UPDATE_METHOD, &params)
            .await
    }

    /// Deletes a project at `revision`, with its sessions and memories.
    pub async fn delete_project(
        &self,
        project: cookie_agent_protocol::ProjectId,
        revision: impl Into<String>,
    ) -> Result<cookie_agent_protocol::ProjectDeleteResult, ClientError> {
        self.call(
            cookie_agent_protocol::PROJECT_DELETE_METHOD,
            &cookie_agent_protocol::ProjectDeleteParams {
                project,
                revision: revision.into(),
            },
        )
        .await
    }

    /// Moves the root session `session_id` into `project`, or out of any
    /// project with `None`.
    pub async fn set_session_project(
        &self,
        session_id: SessionId,
        project: Option<cookie_agent_protocol::ProjectId>,
    ) -> Result<cookie_agent_protocol::SessionProjectSetResult, ClientError> {
        self.call(
            cookie_agent_protocol::SESSION_PROJECT_SET_METHOD,
            &cookie_agent_protocol::SessionProjectSetParams {
                session: session_id,
                project,
            },
        )
        .await
    }

    /// Sets option `option_id` of the ACP agent of session `session_id` to
    /// `value`; returns the agent's options after the change.
    pub async fn set_session_agent_option(
        &self,
        session_id: SessionId,
        option_id: String,
        value: String,
    ) -> Result<cookie_agent_protocol::SessionAgentOptionSetResult, ClientError> {
        self.call(
            cookie_agent_protocol::SESSION_AGENT_OPTION_SET_METHOD,
            &cookie_agent_protocol::SessionAgentOptionSetParams {
                session: session_id,
                option_id,
                value,
            },
        )
        .await
    }

    /// Every cron job with its state and history.
    pub async fn list_crons(&self) -> Result<cookie_agent_protocol::CronsListResult, ClientError> {
        self.call(
            cookie_agent_protocol::CRON_LIST_METHOD,
            &cookie_agent_protocol::CronsListParams {},
        )
        .await
    }

    /// Creates a cron job.
    pub async fn create_cron(
        &self,
        params: cookie_agent_protocol::CronCreateParams,
    ) -> Result<cookie_agent_protocol::CronJobResult, ClientError> {
        self.call(cookie_agent_protocol::CRON_CREATE_METHOD, &params)
            .await
    }

    /// Changes a cron job.
    pub async fn update_cron(
        &self,
        params: cookie_agent_protocol::CronUpdateParams,
    ) -> Result<cookie_agent_protocol::CronJobResult, ClientError> {
        self.call(cookie_agent_protocol::CRON_UPDATE_METHOD, &params)
            .await
    }

    /// Deletes a cron job; its run sessions stay.
    pub async fn delete_cron(
        &self,
        id: cookie_agent_protocol::CronJobId,
    ) -> Result<cookie_agent_protocol::CronDeleteResult, ClientError> {
        self.call(
            cookie_agent_protocol::CRON_DELETE_METHOD,
            &cookie_agent_protocol::CronDeleteParams { cron: id },
        )
        .await
    }

    /// Fires a cron job now.
    pub async fn run_cron(
        &self,
        id: cookie_agent_protocol::CronJobId,
    ) -> Result<cookie_agent_protocol::CronRunResult, ClientError> {
        self.call(
            cookie_agent_protocol::CRON_RUN_METHOD,
            &cookie_agent_protocol::CronRunParams { cron: id },
        )
        .await
    }

    /// The forwards, every one or `session`'s tree's (`forward.list`,
    /// client protocol 1.109.0).
    pub async fn list_forwards(
        &self,
        session: Option<cookie_agent_protocol::SessionId>,
    ) -> Result<cookie_agent_protocol::ForwardsListResult, ClientError> {
        self.call(
            cookie_agent_protocol::FORWARD_LIST_METHOD,
            &cookie_agent_protocol::ForwardsListParams { session },
        )
        .await
    }

    /// Makes the user's forward (`forward.create`).
    pub async fn create_forward(
        &self,
        params: cookie_agent_protocol::ForwardCreateParams,
    ) -> Result<cookie_agent_protocol::ForwardResult, ClientError> {
        self.call(cookie_agent_protocol::FORWARD_CREATE_METHOD, &params)
            .await
    }

    /// Changes a forward's title or expiry (`forward.update`).
    pub async fn update_forward(
        &self,
        params: cookie_agent_protocol::ForwardUpdateParams,
    ) -> Result<cookie_agent_protocol::ForwardResult, ClientError> {
        self.call(cookie_agent_protocol::FORWARD_UPDATE_METHOD, &params)
            .await
    }

    /// Stops and deletes a forward (`forward.delete`).
    pub async fn delete_forward(
        &self,
        forward: String,
    ) -> Result<cookie_agent_protocol::ForwardDeleteResult, ClientError> {
        self.call(
            cookie_agent_protocol::FORWARD_DELETE_METHOD,
            &cookie_agent_protocol::ForwardDeleteParams { forward },
        )
        .await
    }

    /// Every webhook with its state and history.
    pub async fn list_webhooks(
        &self,
    ) -> Result<cookie_agent_protocol::WebhooksListResult, ClientError> {
        self.call(
            cookie_agent_protocol::WEBHOOK_LIST_METHOD,
            &cookie_agent_protocol::WebhooksListParams {},
        )
        .await
    }

    /// Creates a webhook; the result carries its signing secret once.
    pub async fn create_webhook(
        &self,
        params: cookie_agent_protocol::WebhookCreateParams,
    ) -> Result<cookie_agent_protocol::WebhookResult, ClientError> {
        self.call(cookie_agent_protocol::WEBHOOK_CREATE_METHOD, &params)
            .await
    }

    /// Changes a webhook.
    pub async fn update_webhook(
        &self,
        params: cookie_agent_protocol::WebhookUpdateParams,
    ) -> Result<cookie_agent_protocol::WebhookResult, ClientError> {
        self.call(cookie_agent_protocol::WEBHOOK_UPDATE_METHOD, &params)
            .await
    }

    /// Deletes a webhook; its sessions stay.
    pub async fn delete_webhook(
        &self,
        id: cookie_agent_protocol::WebhookId,
    ) -> Result<cookie_agent_protocol::WebhookDeleteResult, ClientError> {
        self.call(
            cookie_agent_protocol::WEBHOOK_DELETE_METHOD,
            &cookie_agent_protocol::WebhookDeleteParams { webhook: id },
        )
        .await
    }

    /// Gives a webhook a new URL token or signing secret.
    pub async fn rotate_webhook(
        &self,
        id: cookie_agent_protocol::WebhookId,
        what: cookie_agent_protocol::WebhookRotate,
    ) -> Result<cookie_agent_protocol::WebhookResult, ClientError> {
        self.call(
            cookie_agent_protocol::WEBHOOK_ROTATE_METHOD,
            &cookie_agent_protocol::WebhookRotateParams { webhook: id, what },
        )
        .await
    }

    /// A webhook's signing secret, or bearer token.
    pub async fn webhook_secret(
        &self,
        id: cookie_agent_protocol::WebhookId,
    ) -> Result<cookie_agent_protocol::WebhookSecretResult, ClientError> {
        self.call(
            cookie_agent_protocol::WEBHOOK_SECRET_METHOD,
            &cookie_agent_protocol::WebhookSecretParams { webhook: id },
        )
        .await
    }

    /// One event of a webhook's history with its request.
    pub async fn webhook_event(
        &self,
        id: cookie_agent_protocol::WebhookId,
        event: String,
    ) -> Result<cookie_agent_protocol::WebhookEventResult, ClientError> {
        self.call(
            cookie_agent_protocol::WEBHOOK_EVENT_METHOD,
            &cookie_agent_protocol::WebhookEventParams { webhook: id, event },
        )
        .await
    }

    /// Delivers a test event.
    pub async fn test_webhook(
        &self,
        params: cookie_agent_protocol::WebhookTestParams,
    ) -> Result<cookie_agent_protocol::WebhookTestResult, ClientError> {
        self.call(cookie_agent_protocol::WEBHOOK_TEST_METHOD, &params)
            .await
    }

    /// The daemon's push key and the browsers it pushes to.
    pub async fn get_notifications(
        &self,
    ) -> Result<cookie_agent_protocol::NotificationsGetResult, ClientError> {
        self.call(
            cookie_agent_protocol::NOTIFICATION_GET_METHOD,
            &cookie_agent_protocol::NotificationsGetParams {},
        )
        .await
    }

    /// Registers a browser's push subscription.
    pub async fn subscribe_notifications(
        &self,
        params: cookie_agent_protocol::NotificationsSubscribeParams,
    ) -> Result<cookie_agent_protocol::NotificationsSubscribeResult, ClientError> {
        self.call(
            cookie_agent_protocol::NOTIFICATION_SUBSCRIBE_METHOD,
            &params,
        )
        .await
    }

    /// Removes a push subscription.
    pub async fn unsubscribe_notifications(
        &self,
        id: String,
    ) -> Result<cookie_agent_protocol::NotificationsUnsubscribeResult, ClientError> {
        self.call(
            cookie_agent_protocol::NOTIFICATION_UNSUBSCRIBE_METHOD,
            &cookie_agent_protocol::NotificationsUnsubscribeParams { notification: id },
        )
        .await
    }

    /// Sends a test push to one subscription.
    pub async fn test_notifications(
        &self,
        id: String,
    ) -> Result<cookie_agent_protocol::NotificationsTestResult, ClientError> {
        self.call(
            cookie_agent_protocol::NOTIFICATION_TEST_METHOD,
            &cookie_agent_protocol::NotificationsTestParams { notification: id },
        )
        .await
    }

    /// Tells the daemon what this connection shows the user: a session the
    /// user looks at, or `None` when the user is not there.
    pub async fn set_presence(
        &self,
        session: Option<cookie_agent_protocol::SessionId>,
    ) -> Result<cookie_agent_protocol::ClientPresenceResult, ClientError> {
        self.call(
            cookie_agent_protocol::CLIENT_PRESENCE_METHOD,
            &cookie_agent_protocol::ClientPresenceParams { session },
        )
        .await
    }

    /// Marks the root sessions `session_ids` unread or read (client
    /// protocol 1.51.0).
    pub async fn set_session_unread(
        &self,
        session_ids: Vec<cookie_agent_protocol::SessionId>,
        unread: bool,
    ) -> Result<cookie_agent_protocol::SessionUnreadSetResult, ClientError> {
        self.call(
            cookie_agent_protocol::SESSION_UNREAD_SET_METHOD,
            &cookie_agent_protocol::SessionUnreadSetParams {
                sessions: session_ids,
                unread,
            },
        )
        .await
    }

    /// Pins or unpins the root sessions `session_ids` (client protocol
    /// 1.66.0).
    pub async fn set_session_pinned(
        &self,
        session_ids: Vec<cookie_agent_protocol::SessionId>,
        pinned: bool,
    ) -> Result<cookie_agent_protocol::SessionPinSetResult, ClientError> {
        self.call(
            cookie_agent_protocol::SESSION_PIN_SET_METHOD,
            &cookie_agent_protocol::SessionPinSetParams {
                sessions: session_ids,
                pinned,
            },
        )
        .await
    }

    /// The configured plugins, in the order their hooks run.
    pub async fn list_plugins(
        &self,
    ) -> Result<cookie_agent_protocol::PluginsListResult, ClientError> {
        self.call(
            cookie_agent_protocol::PLUGIN_LIST_METHOD,
            &cookie_agent_protocol::PluginsListParams {},
        )
        .await
    }

    /// Starts plugin `name` again now.
    pub async fn restart_plugin(
        &self,
        name: String,
    ) -> Result<cookie_agent_protocol::PluginsRestartResult, ClientError> {
        self.call(
            cookie_agent_protocol::PLUGIN_RESTART_METHOD,
            &cookie_agent_protocol::PluginsRestartParams { name },
        )
        .await
    }

    /// Plugin `name`'s settings form and the values a client may see.
    pub async fn plugin_settings(
        &self,
        name: String,
    ) -> Result<cookie_agent_protocol::PluginsSettingsGetResult, ClientError> {
        self.call(
            cookie_agent_protocol::PLUGIN_SETTINGS_GET_METHOD,
            &cookie_agent_protocol::PluginsSettingsGetParams { name },
        )
        .await
    }

    /// Changes plugin `name`'s settings: each field of `values` takes its
    /// value, or loses it for `None`.
    pub async fn set_plugin_settings(
        &self,
        name: String,
        values: std::collections::BTreeMap<String, Option<cookie_agent_protocol::ElicitationValue>>,
    ) -> Result<cookie_agent_protocol::PluginsSettingsSetResult, ClientError> {
        self.call(
            cookie_agent_protocol::PLUGIN_SETTINGS_SET_METHOD,
            &cookie_agent_protocol::PluginsSettingsSetParams { name, values },
        )
        .await
    }

    /// The daemon's configuration documents on disk.
    pub async fn get_config(&self) -> Result<cookie_agent_protocol::ConfigGetResult, ClientError> {
        self.call(
            cookie_agent_protocol::CONFIG_READ_METHOD,
            &cookie_agent_protocol::ConfigGetParams {},
        )
        .await
    }

    /// Changes the daemon's configuration; see [`cookie_agent_protocol::ConfigApplyParams`].
    pub async fn apply_config(
        &self,
        params: cookie_agent_protocol::ConfigApplyParams,
    ) -> Result<cookie_agent_protocol::ConfigApplyResult, ClientError> {
        self.call(cookie_agent_protocol::CONFIG_APPLY_METHOD, &params)
            .await
    }

    /// Re-reads the daemon's configuration from disk and applies it.
    pub async fn reload_config(
        &self,
    ) -> Result<cookie_agent_protocol::ConfigReloadResult, ClientError> {
        self.call(
            cookie_agent_protocol::CONFIG_RELOAD_METHOD,
            &cookie_agent_protocol::ConfigReloadParams {},
        )
        .await
    }

    /// Asks the daemon to restart `when` it says; see
    /// [`cookie_agent_protocol::DaemonRestartParams`].
    pub async fn restart_daemon(
        &self,
        when: cookie_agent_protocol::RestartWhen,
    ) -> Result<cookie_agent_protocol::DaemonRestartResult, ClientError> {
        self.call(
            cookie_agent_protocol::DAEMON_RESTART_METHOD,
            &cookie_agent_protocol::DaemonRestartParams { when },
        )
        .await
    }

    /// The daemon's status (client protocol 1.65.0), answered while it
    /// starts too.
    pub async fn daemon_status(&self) -> Result<cookie_agent_protocol::DaemonStatus, ClientError> {
        self.call(
            cookie_agent_protocol::DAEMON_STATUS_METHOD,
            &cookie_agent_protocol::DaemonStatusParams {},
        )
        .await
    }

    /// Waits until a daemon that answered the handshake with `hello` is
    /// ready, asking for its status every 250 ms and handing each
    /// one to `progress` meanwhile. A daemon whose startup fails is its
    /// error; one ready already, or too old to say, returns at once.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn wait_ready(
        &self,
        hello: &ServerHello,
        progress: impl FnMut(&cookie_agent_protocol::DaemonStatus),
    ) -> Result<(), ClientError> {
        self.wait_ready_with(hello, progress, tokio::time::sleep)
            .await
    }

    /// [`Self::wait_ready`], waiting between asks with `sleep`, as a
    /// browser must.
    pub async fn wait_ready_with<F: std::future::Future<Output = ()>>(
        &self,
        hello: &ServerHello,
        mut progress: impl FnMut(&cookie_agent_protocol::DaemonStatus),
        sleep: impl Fn(Duration) -> F,
    ) -> Result<(), ClientError> {
        use cookie_agent_protocol::DaemonPhase;
        let Some(mut status) = hello.status.clone() else {
            return Ok(());
        };
        loop {
            match status.phase {
                DaemonPhase::Starting => progress(&status),
                DaemonPhase::Failed => {
                    return Err(ClientError::Rpc(status.error.unwrap_or_else(|| {
                        cookie_agent_protocol::errors::DAEMON_START_FAILED
                            .error()
                            .build()
                    })));
                }
                _ => return Ok(()),
            }
            sleep(READY_POLL).await;
            status = self.daemon_status().await?;
        }
    }

    /// Whether the daemon is set up.
    pub async fn get_onboarding(
        &self,
    ) -> Result<cookie_agent_protocol::OnboardingStatus, ClientError> {
        self.call(
            cookie_agent_protocol::ONBOARDING_GET_METHOD,
            &cookie_agent_protocol::OnboardingGetParams {},
        )
        .await
    }

    /// Sets the models and installs the starter kit; see
    /// [`cookie_agent_protocol::OnboardingRunParams`].
    pub async fn run_onboarding(
        &self,
        params: cookie_agent_protocol::OnboardingRunParams,
    ) -> Result<cookie_agent_protocol::OnboardingRunResult, ClientError> {
        self.call(cookie_agent_protocol::ONBOARDING_RUN_METHOD, &params)
            .await
    }

    /// Asks the daemon whether an address reaches it; see
    /// [`cookie_agent_protocol::AddressCheckParams`].
    pub async fn check_address(
        &self,
        params: cookie_agent_protocol::AddressCheckParams,
    ) -> Result<cookie_agent_protocol::AddressCheckResult, ClientError> {
        self.call(cookie_agent_protocol::ADDRESS_CHECK_METHOD, &params)
            .await
    }

    /// Starts a declared ACP agent on a runtime and opens a session to see
    /// that it works; see [`cookie_agent_protocol::AcpCheckParams`].
    pub async fn check_acp_agent(
        &self,
        params: cookie_agent_protocol::AcpCheckParams,
    ) -> Result<cookie_agent_protocol::AcpCheckResult, ClientError> {
        self.call(cookie_agent_protocol::ACP_CHECK_METHOD, &params)
            .await
    }

    pub async fn list_mcp_servers(&self) -> Result<McpServerListResult, ClientError> {
        self.call("mcp.server.list", &McpServerListParams {}).await
    }

    pub async fn add_mcp_server(
        &self,
        params: McpServerAddParams,
    ) -> Result<McpServerMutationResult, ClientError> {
        self.call("mcp.server.create", &params).await
    }

    pub async fn edit_mcp_server(
        &self,
        params: McpServerEditParams,
    ) -> Result<McpServerMutationResult, ClientError> {
        self.call("mcp.server.update", &params).await
    }

    pub async fn remove_mcp_server(
        &self,
        params: McpServerNameParams,
    ) -> Result<McpServerMutationResult, ClientError> {
        self.call("mcp.server.delete", &params).await
    }

    /// Renames a server (client protocol 1.37.0).
    pub async fn rename_mcp_server(
        &self,
        params: cookie_agent_protocol::McpServerRenameParams,
    ) -> Result<McpServerMutationResult, ClientError> {
        self.call(cookie_agent_protocol::MCP_SERVER_RENAME_METHOD, &params)
            .await
    }

    pub async fn set_mcp_server_enabled(
        &self,
        params: McpServerSetEnabledParams,
    ) -> Result<McpServerMutationResult, ClientError> {
        self.call("mcp.server.set_enabled", &params).await
    }

    pub async fn reconnect_mcp_server(
        &self,
        params: McpServerReconnectParams,
    ) -> Result<McpServerMutationResult, ClientError> {
        self.call("mcp.server.reconnect", &params).await
    }

    pub async fn persist_mcp_server(
        &self,
        params: McpServerPersistParams,
    ) -> Result<McpServerMutationResult, ClientError> {
        self.call("mcp.server.persist", &params).await
    }

    /// Start an initial cursor replay. Its contents are delivered only through
    /// [`Client::subscribe_deliveries`].
    pub async fn subscribe_events(
        &self,
        session_id: SessionId,
        cursor: Option<u64>,
    ) -> Result<(), ClientError> {
        self.subscribe_events_at(session_id, cursor, None).await
    }

    /// [`Self::subscribe_events`] for a reader that knows when the event at
    /// `cursor` was written, as one that reconnected does: this connection
    /// has no record of it. A revert that has since replaced that event
    /// starts the view over from scratch.
    pub async fn subscribe_events_at(
        &self,
        session_id: SessionId,
        cursor: Option<u64>,
        cursor_timestamp: Option<Timestamp>,
    ) -> Result<(), ClientError> {
        self.subscribe_events_from(session_id, cursor, cursor_timestamp, None)
            .await
    }

    /// [`Self::subscribe_events_at`] that reads on from `cursor` only when
    /// what follows it fits in `max_bytes` (the daemon's default budget when
    /// `None`), and otherwise rebuilds the session from its newest events as
    /// a first subscription does: a client that was away a long time reads at
    /// most one window. The replay's delivery says which happened: a replay
    /// that is a rebuild with a [`ReplayWindow`] replaced what the client
    /// held, and one that is not continues it.
    ///
    /// The daemon decides, so only a daemon whose client protocol version
    /// includes [`cookie_agent_protocol::RESUME_OR_TAIL_SINCE`] is asked, and
    /// only for a client that [`Self::use_history`] reads newest first, from
    /// a nonzero `cursor`; any other request is [`Self::subscribe_events_at`]'s.
    pub async fn subscribe_events_resuming(
        &self,
        session_id: SessionId,
        cursor: u64,
        cursor_timestamp: Option<Timestamp>,
        max_bytes: Option<std::num::NonZeroU32>,
    ) -> Result<(), ClientError> {
        let supported = self
            .daemon_version()
            .is_some_and(|version| version >= cookie_agent_protocol::RESUME_OR_TAIL_SINCE);
        let resume = (supported && cursor > 0 && self.history_reading() == HistoryReading::Newest)
            .then(|| {
                max_bytes.unwrap_or(
                    std::num::NonZeroU32::new(cookie_agent_protocol::HISTORY_WINDOW_DEFAULT_BYTES)
                        .expect("the default budget is not zero"),
                )
            });
        self.subscribe_events_from(session_id, Some(cursor), cursor_timestamp, resume)
            .await
    }

    async fn subscribe_events_from(
        &self,
        session_id: SessionId,
        cursor: Option<u64>,
        cursor_timestamp: Option<Timestamp>,
        resume_bytes: Option<std::num::NonZeroU32>,
    ) -> Result<(), ClientError> {
        let cursor = cursor.unwrap_or(0);
        let reading = self.history_reading();
        let mut request = prepare_subscription(
            &self.subscriptions,
            session_id,
            cursor,
            false,
            cursor == 0,
            reading,
        )
        .await?;
        request.resume_bytes = resume_bytes;
        // The replay runs to completion in its own task. A caller that stops
        // waiting must not strand it half-fetched: the session would stay
        // marked as fetching and refuse every later replay.
        let commands = self.commands.clone();
        let subscriptions = self.subscriptions.clone();
        let recovery = self.recovery.clone();
        rt::spawn(async move {
            let result = request_replay(&commands, request, cursor, cursor_timestamp).await;
            if result.is_err() {
                abort_replay(&subscriptions, session_id).await;
                Self::schedule_recovery_queue(&recovery, cursor == 0, Some(session_id));
            }
            result
        })
        .await
        .map_err(|_| ClientError::Closed)?
    }

    /// Whether the last replay [`Self::subscribe_events`] finished for
    /// `session_id` registered the live tail: the daemon owns the session
    /// (client protocol 1.64.0; `false` from an older daemon).
    pub async fn subscription_is_live(&self, session_id: SessionId) -> bool {
        self.subscriptions
            .lock()
            .await
            .get(&session_id)
            .is_some_and(|subscription| subscription.live)
    }

    /// End this connection's live tail for `session_id`
    /// (`event.unsubscribe`). Messages still in flight for it are dropped,
    /// and recovery leaves it alone until [`Self::subscribe_events`] is
    /// called for it again.
    pub async fn unsubscribe_events(
        &self,
        session_id: SessionId,
    ) -> Result<cookie_agent_protocol::EventsUnsubscribeResult, ClientError> {
        if let Some(subscription) = self.subscriptions.lock().await.get_mut(&session_id) {
            subscription.closed = true;
        }
        self.call(
            cookie_agent_protocol::EVENT_UNSUBSCRIBE_METHOD,
            &cookie_agent_protocol::EventsUnsubscribeParams {
                session: session_id,
            },
        )
        .await
    }

    /// Recover one session. `full_replay` is used when its local projection is
    /// no longer trustworthy.
    pub fn recover_session(&self, session_id: SessionId, full_replay: bool) {
        Self::schedule_recovery_queue(&self.recovery, full_replay, Some(session_id));
    }

    fn schedule_recovery_queue(
        recovery: &Arc<RecoveryQueue>,
        full_replay: bool,
        session_id: Option<SessionId>,
    ) {
        let mut state = recovery.state.lock().expect("recovery queue lock");
        if state.queued {
            state.follow_up = true;
            state.follow_up_full |= full_replay;
            if state.follow_up_session != session_id {
                state.follow_up_session = None;
            }
            return;
        }
        state.queued = true;
        state.follow_up_session = session_id;
        if recovery.sender.send((full_replay, session_id)).is_err() {
            state.queued = false;
        }
    }

    /// Calls `method`.
    pub async fn call<P, R>(&self, method: &str, params: &P) -> Result<R, ClientError>
    where
        P: Serialize + ?Sized,
        R: DeserializeOwned,
    {
        // Serialized here, so the request's future below is one type for
        // every method rather than one per parameter type: a client of many
        // methods (the browser's) would otherwise carry a copy of it each.
        let params = serde_json::to_value(params)?;
        let result = send_command(&self.commands, method, params, None, false).await?;
        Ok(serde_json::from_str(result.get())?)
    }

    /// Send a secret-bearing request from wiping process-owned buffers.
    ///
    /// The owned params are dropped immediately after serialization. The
    /// serialized JSON is wiped when dispatch completes or is cancelled.
    pub async fn call_sensitive<P, R>(&self, method: &str, params: P) -> Result<R, ClientError>
    where
        P: Serialize,
        R: DeserializeOwned,
    {
        let value = SensitiveJson(serde_json::to_value(&params)?);
        drop(params);
        let result = send_sensitive_command(&self.commands, method, value).await?;
        Ok(serde_json::from_str(result.get())?)
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    fn pending_command_count(&self) -> usize {
        self.pending_command_count.load(Ordering::Relaxed)
    }
}

/// The outcome of an open result, or [`ClientError::UnknownOutcome`].
fn known_outcome<T: cookie_agent_protocol::OpenTagged>(
    method: &str,
    result: cookie_agent_protocol::Open<T>,
) -> Result<T, ClientError> {
    match result {
        cookie_agent_protocol::Open::Known(result) => Ok(result),
        cookie_agent_protocol::Open::Unknown { tag, .. } => Err(ClientError::UnknownOutcome {
            method: method.to_owned(),
            outcome: tag,
        }),
    }
}

async fn prepare_subscription(
    subscriptions: &Arc<Mutex<HashMap<SessionId, Subscription>>>,
    session_id: SessionId,
    cursor: u64,
    recovering: bool,
    rebuild: bool,
    reading: HistoryReading,
) -> Result<ReplayRequest, ClientError> {
    let mut subscriptions = subscriptions.lock().await;
    let subscription = subscriptions.entry(session_id).or_default();
    subscription.closed = false;
    subscription.reading = reading;
    if subscription.fetching {
        if recovering {
            subscription.recovery_requested =
                Some(subscription.recovery_requested.unwrap_or(false) || rebuild);
        }
        return Err(ClientError::ReplayInProgress);
    }
    subscription.rollback_cursor = subscription.cursor;
    subscription.rollback_cursor_timestamp = subscription.cursor_timestamp;
    if cursor != subscription.cursor {
        subscription.cursor_timestamp = None;
    }
    subscription.cursor = cursor;
    subscription.fetching = true;
    subscription.rebuild = rebuild;
    if rebuild && recovering {
        subscription.generation += 1;
    }
    subscription.next_attempt += 1;
    subscription.active_attempt = subscription.next_attempt;
    Ok(ReplayRequest {
        session_id,
        generation: subscription.generation,
        rebuild,
        attempt: subscription.active_attempt,
        reading,
        resume_bytes: None,
    })
}

async fn abort_replay(
    subscriptions: &Mutex<HashMap<SessionId, Subscription>>,
    session_id: SessionId,
) {
    if let Some(subscription) = subscriptions.lock().await.get_mut(&session_id) {
        subscription.abort_replay();
    }
}

async fn request_replay(
    commands: &mpsc::Sender<Command>,
    replay: ReplayRequest,
    cursor: u64,
    cursor_timestamp: Option<Timestamp>,
) -> Result<(), ClientError> {
    request_replay_with_timeout(
        commands,
        replay,
        cursor,
        cursor_timestamp,
        REPLAY_RESPONSE_TIMEOUT,
    )
    .await
}

/// Fetch a replay page by page. The connection task holds the pages and
/// delivers the whole replay once the final page arrives; each page's
/// response names the cursor of the next one, or is `null` after the last.
/// Only the first page checks `cursor_timestamp`: later pages start from
/// events this same replay just received.
async fn request_replay_with_timeout(
    commands: &mpsc::Sender<Command>,
    replay: ReplayRequest,
    mut cursor: u64,
    mut cursor_timestamp: Option<Timestamp>,
    timeout: Duration,
) -> Result<(), ClientError> {
    loop {
        // A rebuild newest first asks for the newest events, in one answer
        // that also registers the tail.
        let tail = cursor == 0 && replay.reading == HistoryReading::Newest;
        // The first page of a resume asks for the events after the cursor
        // or else the tail, in one answer, which no page follows.
        let resume = replay.resume_bytes.filter(|_| !tail && !replay.rebuild);
        let params = EventsSubscribeParams {
            session: replay.session_id,
            cursor: (!tail).then_some(cursor),
            cursor_timestamp: if tail { None } else { cursor_timestamp.take() },
            limit: (!tail && resume.is_none()).then_some(REPLAY_PAGE_EVENTS),
            view: replay.reading.view(),
            from: tail.then_some(cookie_agent_protocol::EventsFrom::Tail),
            max_bytes: resume,
        };
        let (response, receiver) = oneshot::channel();
        let (written, written_receiver) = oneshot::channel();
        let command = Command {
            id: NEXT_REQUEST_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            method: "event.subscribe".to_owned(),
            params: SerializedParams {
                value: serde_json::to_value(params)?,
                sensitive: false,
            },
            replay: Some(replay),
            written: Some(written),
            response,
        };
        rt::timeout(REPLAY_QUEUE_TIMEOUT, async {
            commands
                .send(command)
                .await
                .map_err(|_| ClientError::Closed)?;
            // A command dropped unwritten still resolves through `receiver`.
            let _ = written_receiver.await;
            Ok::<_, ClientError>(())
        })
        .await
        .map_err(|_| ClientError::ReplayTimedOut)??;
        let next = rt::timeout(timeout, receiver)
            .await
            .map_err(|_| ClientError::ReplayTimedOut)?
            .map_err(|_| ClientError::Closed)??;
        match serde_json::from_str::<Option<u64>>(next.get())? {
            Some(next) => cursor = next,
            None => return Ok(()),
        }
    }
}

async fn send_command(
    commands: &mpsc::Sender<Command>,
    method: &str,
    params: serde_json::Value,
    replay: Option<ReplayRequest>,
    sensitive: bool,
) -> CommandResult {
    let (response, receiver) = oneshot::channel();
    let id = NEXT_REQUEST_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let params = SerializedParams {
        value: params,
        sensitive,
    };
    commands
        .send(Command {
            id,
            method: method.to_owned(),
            params,
            replay,
            written: None,
            response,
        })
        .await
        .map_err(|_| ClientError::Closed)?;
    receiver.await.map_err(|_| ClientError::Closed)?
}

pub(in crate::client) async fn send_sensitive_command(
    commands: &mpsc::Sender<Command>,
    method: &str,
    mut params: SensitiveJson,
) -> CommandResult {
    let (response, receiver) = oneshot::channel();
    let id = NEXT_REQUEST_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let params = SerializedParams {
        value: params.take(),
        sensitive: true,
    };
    commands
        .send(Command {
            id,
            method: method.to_owned(),
            params,
            replay: None,
            written: None,
            response,
        })
        .await
        .map_err(|_| ClientError::Closed)?;
    receiver.await.map_err(|_| ClientError::Closed)?
}

fn zeroize_json(value: &mut Value) {
    match value {
        Value::String(value) => value.zeroize(),
        Value::Array(values) => values.iter_mut().for_each(zeroize_json),
        Value::Object(values) => values.values_mut().for_each(zeroize_json),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn spawn_recovery_worker(
    commands: mpsc::Sender<Command>,
    subscriptions: Arc<Mutex<HashMap<SessionId, Subscription>>>,
    mut receiver: mpsc::UnboundedReceiver<(bool, Option<SessionId>)>,
    recovery: Arc<RecoveryQueue>,
    controls: mpsc::UnboundedSender<ConnectionControl>,
    replay_timeout: Duration,
) {
    let weak_recovery = Arc::downgrade(&recovery);
    rt::spawn(async move {
        while let Some((mut full_replay, mut only_session)) = receiver.recv().await {
            loop {
                let mut pauses = RECOVERY_BACKOFF.delays();
                for attempt in 0..RECOVERY_ATTEMPTS {
                    if weak_recovery.upgrade().is_none() {
                        return;
                    }
                    match recover_all(
                        &commands,
                        &subscriptions,
                        full_replay,
                        only_session,
                        replay_timeout,
                    )
                    .await
                    {
                        Ok(()) => break,
                        Err(error) => {
                            if attempt + 1 == RECOVERY_ATTEMPTS {
                                let _ = controls.send(ConnectionControl::RecoveryFailed {
                                    session_id: only_session,
                                    error: error.to_string(),
                                });
                                break;
                            }
                            rt::sleep(pauses.next_delay()).await;
                        }
                    }
                }
                let next = {
                    let Some(recovery) = weak_recovery.upgrade() else {
                        return;
                    };
                    let mut state = recovery.state.lock().expect("recovery queue lock");
                    if state.follow_up {
                        state.follow_up = false;
                        Some((
                            std::mem::take(&mut state.follow_up_full),
                            state.follow_up_session.take(),
                        ))
                    } else {
                        state.queued = false;
                        None
                    }
                };
                let Some(next) = next else { break };
                (full_replay, only_session) = next;
            }
        }
    });
}

async fn recover_all(
    commands: &mpsc::Sender<Command>,
    subscriptions: &Arc<Mutex<HashMap<SessionId, Subscription>>>,
    full_replay: bool,
    only_session: Option<SessionId>,
    replay_timeout: Duration,
) -> Result<(), ClientError> {
    let targets = {
        let mut subscriptions = subscriptions.lock().await;
        subscriptions
            .iter_mut()
            .filter_map(|(session_id, subscription)| {
                if only_session.is_some_and(|wanted| wanted != *session_id) || subscription.closed {
                    return None;
                }
                if subscription.fetching {
                    subscription.recovery_requested =
                        Some(subscription.recovery_requested.unwrap_or(false) || full_replay);
                    return None;
                }
                subscription.rollback_cursor = subscription.cursor;
                subscription.rollback_cursor_timestamp = subscription.cursor_timestamp;
                let rebuild = full_replay;
                let cursor = if rebuild { 0 } else { subscription.cursor };
                if rebuild {
                    subscription.cursor_timestamp = None;
                }
                subscription.cursor = cursor;
                subscription.fetching = true;
                subscription.rebuild = rebuild;
                if rebuild {
                    subscription.generation += 1;
                }
                subscription.next_attempt += 1;
                subscription.active_attempt = subscription.next_attempt;
                Some((
                    ReplayRequest {
                        session_id: *session_id,
                        generation: subscription.generation,
                        rebuild,
                        attempt: subscription.active_attempt,
                        reading: subscription.reading,
                        resume_bytes: None,
                    },
                    cursor,
                    subscription.cursor_timestamp,
                ))
            })
            .collect::<Vec<_>>()
    };
    for (request, cursor, cursor_timestamp) in targets {
        let session_id = request.session_id;
        if let Err(error) =
            request_replay_with_timeout(commands, request, cursor, cursor_timestamp, replay_timeout)
                .await
        {
            let mut subscriptions = subscriptions.lock().await;
            if let Some(subscription) = subscriptions.get_mut(&session_id) {
                subscription.abort_replay();
            }
            return Err(error);
        }
    }
    Ok(())
}

static NEXT_REQUEST_ID: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(1);

struct ConnectionTask {
    commands: mpsc::Receiver<Command>,
    controls: mpsc::UnboundedReceiver<ConnectionControl>,
    deliveries: Deliveries,
    subscriptions: Arc<Mutex<HashMap<SessionId, Subscription>>>,
    recovery: Arc<RecoveryQueue>,
    pending_command_count: Arc<AtomicUsize>,
    shutdown: tokio_util::sync::CancellationToken,
}

async fn connection_task<S>(mut stream: S, mut task: ConnectionTask)
where
    S: Transport,
{
    let mut pending = HashMap::new();
    let mut failure = None;
    // Drops calls whose callers stopped waiting; it only runs while calls are pending.
    let mut prune = rt::interval(Duration::from_millis(100));
    loop {
        tokio::select! {
            () = task.shutdown.cancelled() => break,
            Some(command) = task.commands.recv() => {
                prune_cancelled_commands(&mut pending);
                if !command.response.is_closed() {
                    let request = BorrowedRequest {
                        jsonrpc: "2.0",
                        id: command.id,
                        method: &command.method,
                        params: &command.params.value,
                    };
                    match serialize_outbound_frame(request, command.params.sensitive) {
                        Ok(frame) => match send_outbound_frame(&mut stream, frame).await {
                            Ok(()) => {
                                if let Some(written) = command.written {
                                    let _ = written.send(());
                                }
                                pending.insert(command.id, PendingCommand { replay: command.replay, response: command.response });
                            }
                            Err(error) => {
                                let message = format!("sending {}: {}", command.method, cookie_agent_protocol::diagnostics::error_chain(&error));
                                let _ = command.response.send(Err(ClientError::Transport(message.clone())));
                                failure = Some(message);
                                break;
                            }
                        },
                        Err(error) => { let _ = command.response.send(Err(ClientError::InvalidFrame(error))); }
                    }
                }
            }
            Some(control) = task.controls.recv() => match control {
                ConnectionControl::RecoveryFailed { session_id, error } => {
                    let _ = task.deliveries.send(ClientDelivery::RecoveryFailed { session_id, error });
                }
            },
            _ = prune.tick(), if !pending.is_empty() => {
                prune_cancelled_commands(&mut pending);
            }
            incoming = stream.recv() => {
                let frame = match incoming {
                    Ok(Some(frame)) => frame,
                    Ok(None) => break,
                    Err(error) => {
                        failure = Some(format!("receiving response: {}", cookie_agent_protocol::diagnostics::error_chain(&error)));
                        break;
                    }
                };
                prune_cancelled_commands(&mut pending);
                if let Err(error) = handle_frame(
                    frame,
                    &mut pending,
                    &task.deliveries,
                    &task.subscriptions,
                    &task.recovery,
                ).await {
                    // A frame that is not JSON-RPC at all ends the
                    // connection; an unreadable notification never gets here.
                    failure = Some(format!(
                        "the daemon sent a frame that is not JSON-RPC: {}",
                        cookie_agent_protocol::diagnostics::error_chain(&error)
                    ));
                    break;
                }
            }
            else => break,
        }
        task.pending_command_count
            .store(pending.len(), Ordering::Relaxed);
    }
    for (_, pending) in pending {
        let error = failure.as_ref().map_or(ClientError::Closed, |message| {
            ClientError::Transport(message.clone())
        });
        let _ = pending.response.send(Err(error));
    }
    if let Some(error) = failure {
        let _ = task.deliveries.send(ClientDelivery::Disconnected { error });
    }
    task.pending_command_count.store(0, Ordering::Relaxed);
}

fn serialize_outbound_frame(
    request: BorrowedRequest<'_>,
    sensitive: bool,
) -> Result<OutboundFrame, serde_json::Error> {
    if sensitive {
        serde_json::to_string(&request)
            .map(SensitiveFrame::new)
            .map(OutboundFrame::Sensitive)
    } else {
        serde_json::to_string(&request)
            .map(MessageFrame::Text)
            .map(OutboundFrame::Public)
    }
}

async fn send_outbound_frame<S>(stream: &mut S, frame: OutboundFrame) -> Result<(), TransportError>
where
    S: Transport,
{
    match frame {
        OutboundFrame::Public(frame) => stream.send(frame).await,
        OutboundFrame::Sensitive(mut frame) => {
            // Move the sole serialized allocation into the transport. Dropping
            // before this point wipes it; after this point the transport owns
            // any frame/socket copies and defines their lifetime.
            let text = std::mem::take(&mut *frame.text);
            stream.send(MessageFrame::Text(text)).await
        }
    }
}

#[cfg(test)]
static PROVIDER_CONNECT_WIPE_COUNT: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
static SENSITIVE_SERIALIZED_WIPE_COUNT: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
static SENSITIVE_FRAME_WIPE_COUNT: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
fn record_provider_connect_wipe() {
    PROVIDER_CONNECT_WIPE_COUNT.fetch_add(1, Ordering::Relaxed);
}

#[cfg(not(test))]
fn record_provider_connect_wipe() {}

#[cfg(test)]
fn record_sensitive_serialized_wipe() {
    SENSITIVE_SERIALIZED_WIPE_COUNT.fetch_add(1, Ordering::Relaxed);
}

#[cfg(not(test))]
fn record_sensitive_serialized_wipe() {}

#[cfg(test)]
fn record_sensitive_frame_wipe() {
    SENSITIVE_FRAME_WIPE_COUNT.fetch_add(1, Ordering::Relaxed);
}

#[cfg(not(test))]
fn record_sensitive_frame_wipe() {}

fn prune_cancelled_commands(pending: &mut HashMap<i64, PendingCommand>) {
    pending.retain(|_, command| !command.response.is_closed());
}

/// A JSON-RPC message from the server. Its result or params stay
/// unparsed text until the receiver decodes them into the type it expects.
/// The envelope is information: members it does not name are ignored.
#[derive(Deserialize)]
struct IncomingMessage<'a> {
    /// Checked while parsing; nothing reads it after.
    #[serde(rename = "jsonrpc")]
    _jsonrpc: JsonRpcVersion,
    #[serde(default, deserialize_with = "present")]
    id: Option<JsonRpcId>,
    #[serde(default, borrow)]
    method: Option<std::borrow::Cow<'a, str>>,
    #[serde(default, borrow, deserialize_with = "present")]
    params: Option<&'a RawValue>,
    #[serde(default, borrow, deserialize_with = "present")]
    result: Option<&'a RawValue>,
    #[serde(default)]
    error: Option<JsonRpcError>,
}

/// A field that is present, even as `null`.
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// Just the id of a message that failed to parse, to fail the call it answers.
#[derive(Deserialize)]
struct IncomingId {
    #[serde(default)]
    id: Option<JsonRpcId>,
}

async fn handle_frame(
    frame: MessageFrame,
    pending: &mut HashMap<i64, PendingCommand>,
    deliveries: &Deliveries,
    subscriptions: &Arc<Mutex<HashMap<SessionId, Subscription>>>,
    recovery: &Arc<RecoveryQueue>,
) -> Result<(), ClientError> {
    let serialized;
    let bytes: &[u8] = match &frame {
        MessageFrame::Text(text) => text.as_bytes(),
        MessageFrame::Bytes(bytes) => bytes,
        MessageFrame::Value(value) => {
            serialized = serde_json::to_vec(value)?;
            &serialized
        }
    };
    let message =
        match serde_json::from_slice::<IncomingMessage<'_>>(bytes).and_then(validate_incoming) {
            Ok(message) => message,
            Err(error) => {
                if let Ok(IncomingId {
                    id: Some(JsonRpcId::Number(id)),
                }) = serde_json::from_slice(bytes)
                    && let Some(command) = pending.remove(&id)
                {
                    let _ = command.response.send(Err(ClientError::InvalidFrame(error)));
                    return Ok(());
                }
                return Err(ClientError::InvalidFrame(error));
            }
        };
    if let Some(id) = message.id {
        let result = match (message.result, message.error) {
            (Some(result), None) => Ok(result),
            (None, Some(error)) => Err(ClientError::Rpc(error)),
            _ => unreachable!("validated as a response"),
        };
        if let JsonRpcId::Number(id) = id
            && let Some(command) = pending.remove(&id)
        {
            match (command.replay, result) {
                (Some(replay), Ok(result)) => {
                    match serde_json::from_str::<ReplayPageWire>(result.get()) {
                        Ok(result) if result.stale_cursor => {
                            // A revert replaced the event at the cursor while
                            // this view was away: what it holds past the cut
                            // is wrong, so it starts over from scratch. The
                            // replay ends before its caller hears back, so a
                            // recovery worker waiting on it finds the session
                            // free for the full replay queued here.
                            abort_stale_replay(replay, subscriptions).await;
                            Client::schedule_recovery_queue(
                                recovery,
                                true,
                                Some(replay.session_id),
                            );
                            let _ = command.response.send(Ok(replay_next(None)));
                        }
                        Ok(result) => {
                            // A resume the daemon answered with a tail
                            // rebuilds the view, as a first subscription
                            // does.
                            let replay = if replay.resume_bytes.is_some()
                                && !replay.rebuild
                                && result.window.is_some()
                            {
                                turn_into_rebuild(replay, subscriptions).await
                            } else {
                                replay
                            };
                            let has_more = result.has_more;
                            if !has_more {
                                note_live(replay, result.live, subscriptions).await;
                            }
                            let page = result.read(replay.session_id, deliveries);
                            let (page, cut, window) = if has_more {
                                match hold_replay_page(replay, page, subscriptions).await {
                                    Ok(next) => {
                                        let _ = command.response.send(Ok(replay_next(Some(next))));
                                        return Ok(());
                                    }
                                    Err(page) => (page, Vec::new(), None),
                                }
                            } else {
                                (page.events, page.cut, page.window)
                            };
                            let (mut events, mut held_cut) =
                                take_replay_pages(replay, subscriptions).await;
                            events.extend(page);
                            held_cut.extend(cut);
                            let history = (!replay.reading.view().is_full()).then(|| {
                                Box::new(ReplayHistory {
                                    window,
                                    cut: held_cut,
                                })
                            });
                            // The application can now start draining the sole
                            // mpsc consumer while this task injects a large
                            // replay under natural channel backpressure.
                            let _ = command.response.send(Ok(replay_next(None)));
                            begin_replay(
                                replay,
                                events,
                                history,
                                subscriptions,
                                deliveries,
                                recovery,
                            )
                            .await;
                        }
                        Err(error) => {
                            let _ = command.response.send(Err(ClientError::InvalidFrame(error)));
                        }
                    }
                }
                (_, result) => {
                    let _ = command.response.send(result.map(RawValue::to_owned));
                }
            }
        }
        return Ok(());
    }
    let Some(method) = message.method else {
        return Ok(());
    };
    // A notification that does not decode is dropped and reported: no call
    // fails for it, and the next one is read as usual.
    if let Err(error) =
        route_notification(&method, message.params, deliveries, subscriptions, recovery).await
    {
        let _ = deliveries.send(ClientDelivery::Diagnostic {
            message: format!("dropped a `{method}` notification this client cannot read: {error}"),
        });
    }
    Ok(())
}

/// Delivers one notification. A method this build does not know, and a
/// message of an open type with a tag it does not know, are ignored.
async fn route_notification(
    method: &str,
    params: Option<&RawValue>,
    deliveries: &Deliveries,
    subscriptions: &Arc<Mutex<HashMap<SessionId, Subscription>>>,
    recovery: &Arc<RecoveryQueue>,
) -> Result<(), serde_json::Error> {
    let params = params.map_or("null", RawValue::get);
    match method {
        "event.subscription" => {
            if let cookie_agent_protocol::Open::Known(message) = serde_json::from_str::<
                cookie_agent_protocol::Open<ClientSubscriptionMessage>,
            >(params)?
            {
                route_live(message, deliveries, subscriptions, recovery).await;
            }
        }
        "event.plugin" => {
            let event = serde_json::from_str(params)?;
            let _ = deliveries.send(ClientDelivery::PluginEvent(event));
        }
        cookie_agent_protocol::CATALOG_CHANGED_METHOD => {
            let changed = serde_json::from_str(params)?;
            let _ = deliveries.send(ClientDelivery::RuntimeChanged(Box::new(changed)));
        }
        cookie_agent_protocol::SESSION_CHANGED_METHOD => {
            // A change this build does not know may have changed anything
            // the list shows, so it is read as `resync`.
            let changed = serde_json::from_str::<
                cookie_agent_protocol::Open<cookie_agent_protocol::SessionsChangedNotification>,
            >(params)?
            .into_known()
            .unwrap_or(cookie_agent_protocol::SessionsChangedNotification::Resync);
            let _ = deliveries.send(ClientDelivery::SessionsChanged(Box::new(changed)));
        }
        cookie_agent_protocol::MCP_CHANGED_METHOD => {
            let changed: cookie_agent_protocol::McpChangedNotification =
                serde_json::from_str(params)?;
            let _ = deliveries.send(ClientDelivery::McpChanged(changed));
        }
        cookie_agent_protocol::RUNTIME_CHANGED_METHOD => {
            let changed: cookie_agent_protocol::RuntimesChangedNotification =
                serde_json::from_str(params)?;
            let _ = deliveries.send(ClientDelivery::RuntimesChanged(changed));
        }
        cookie_agent_protocol::BACKGROUND_CHANGED_METHOD => {
            let changed: cookie_agent_protocol::BackgroundChangedNotification =
                serde_json::from_str(params)?;
            let _ = deliveries.send(ClientDelivery::BackgroundChanged(changed));
        }
        cookie_agent_protocol::PLUGIN_CHANGED_METHOD => {
            let changed: cookie_agent_protocol::PluginsChangedNotification =
                serde_json::from_str(params)?;
            let _ = deliveries.send(ClientDelivery::PluginsChanged(changed));
        }
        cookie_agent_protocol::MACHINE_CHANGED_METHOD => {
            let changed: cookie_agent_protocol::MachinesChangedNotification =
                serde_json::from_str(params)?;
            let _ = deliveries.send(ClientDelivery::MachinesChanged(changed));
        }
        cookie_agent_protocol::MEMORY_CHANGED_METHOD => {
            let changed: cookie_agent_protocol::MemoryChangedNotification =
                serde_json::from_str(params)?;
            let _ = deliveries.send(ClientDelivery::MemoryChanged(changed));
        }
        cookie_agent_protocol::ASSET_CHANGED_METHOD => {
            let changed: cookie_agent_protocol::AssetsChangedNotification =
                serde_json::from_str(params)?;
            let _ = deliveries.send(ClientDelivery::AssetsChanged(changed));
        }
        cookie_agent_protocol::SHARE_CHANGED_METHOD => {
            let changed: cookie_agent_protocol::SharesChangedNotification =
                serde_json::from_str(params)?;
            let _ = deliveries.send(ClientDelivery::SharesChanged(changed));
        }
        cookie_agent_protocol::UPDATE_CHANGED_METHOD => {
            let _ = deliveries.send(ClientDelivery::UpdateChanged(serde_json::from_str(params)?));
        }
        cookie_agent_protocol::STAR_CHANGED_METHOD => {
            let changed: cookie_agent_protocol::StarChangedNotification =
                serde_json::from_str(params)?;
            let _ = deliveries.send(ClientDelivery::StarChanged(changed));
        }
        cookie_agent_protocol::PROJECT_CHANGED_METHOD => {
            let changed: cookie_agent_protocol::ProjectsChangedNotification =
                serde_json::from_str(params)?;
            let _ = deliveries.send(ClientDelivery::ProjectsChanged(changed));
        }
        cookie_agent_protocol::CRON_CHANGED_METHOD => {
            let changed: cookie_agent_protocol::CronsChangedNotification =
                serde_json::from_str(params)?;
            let _ = deliveries.send(ClientDelivery::CronsChanged(changed));
        }
        cookie_agent_protocol::WEBHOOK_CHANGED_METHOD => {
            let changed: cookie_agent_protocol::WebhooksChangedNotification =
                serde_json::from_str(params)?;
            let _ = deliveries.send(ClientDelivery::WebhooksChanged(changed));
        }
        cookie_agent_protocol::FORWARD_CHANGED_METHOD => {
            let changed: cookie_agent_protocol::ForwardsChangedNotification =
                serde_json::from_str(params)?;
            let _ = deliveries.send(ClientDelivery::ForwardsChanged(changed));
        }
        cookie_agent_protocol::FILE_OP_CHANGED_METHOD => {
            let changed: cookie_agent_protocol::FilesOp = serde_json::from_str(params)?;
            let _ = deliveries.send(ClientDelivery::FilesOpChanged(Box::new(changed)));
        }
        cookie_agent_protocol::NOTIFICATION_CHANGED_METHOD => {
            let changed: cookie_agent_protocol::NotificationsChangedNotification =
                serde_json::from_str(params)?;
            let _ = deliveries.send(ClientDelivery::NotificationsChanged(changed));
        }
        cookie_agent_protocol::DAEMON_STATUS_METHOD => {
            let status: cookie_agent_protocol::DaemonStatus = serde_json::from_str(params)?;
            let _ = deliveries.send(ClientDelivery::DaemonStatus(status));
        }
        cookie_agent_protocol::ONBOARDING_CHANGED_METHOD => {
            let changed: cookie_agent_protocol::OnboardingStatus = serde_json::from_str(params)?;
            let _ = deliveries.send(ClientDelivery::OnboardingChanged(Box::new(changed)));
        }
        _ => {}
    }
    Ok(())
}

/// An `event.subscribe` answer read from its JSON as a client reads one off
/// the connection, for an answer that did not come over it (the service
/// worker's push fetch, offline web app spec section 5): the events this
/// build can read, with the display texts the answer's `spans` name put
/// back. An event this build cannot read is left out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HistoryAnswer {
    pub events: Vec<cookie_agent_protocol::StoredEvent>,
    pub has_more: bool,
    pub stale_cursor: bool,
    /// Present in an answer that is a tail.
    pub window: Option<ReplayWindow>,
    pub cut: Vec<cookie_agent_protocol::CutOutput>,
}

/// Reads the JSON of an `event.subscribe` answer; `None` when it is not
/// one.
#[must_use]
pub fn read_history_answer(json: &str) -> Option<HistoryAnswer> {
    let wire: ReplayPageWire = serde_json::from_str(json).ok()?;
    let events = wire
        .events
        .iter()
        .filter_map(|event| read_event(event, &wire.spans).ok())
        .filter_map(|event| event.into_known().ok())
        .collect();
    Some(HistoryAnswer {
        events,
        has_more: wire.has_more,
        stale_cursor: wire.stale_cursor,
        window: wire.window.map(|window| ReplayWindow {
            header: read_known(&window.header),
            older_cursor: window.older_cursor,
            gap: window.gap,
        }),
        cut: wire.cut,
    })
}

/// An `event.subscribe` page as a client reads it. Each event is read on its
/// own, so one this build cannot read fails neither the page nor the replay.
#[derive(Deserialize)]
struct ReplayPageWire {
    events: Vec<Box<RawValue>>,
    #[serde(default)]
    has_more: bool,
    #[serde(default)]
    stale_cursor: bool,
    #[serde(default)]
    window: Option<ReplayWindowWire>,
    #[serde(default)]
    cut: Vec<cookie_agent_protocol::CutOutput>,
    #[serde(default)]
    spans: Vec<cookie_agent_protocol::OutputSpan>,
    #[serde(default)]
    live: bool,
}

#[derive(Deserialize)]
struct ReplayWindowWire {
    #[serde(default)]
    header: Vec<Box<RawValue>>,
    older_cursor: Option<u64>,
    #[serde(default)]
    gap: Option<cookie_agent_protocol::HistoryGap>,
}

/// A page's events and the sequence of its last record, readable or not:
/// the next page starts after it.
struct ReplayPage {
    events: Vec<ClientEvent>,
    last_seq: Option<u64>,
    cut: Vec<cookie_agent_protocol::CutOutput>,
    window: Option<ReplayWindow>,
}

/// The events of `events` this build can read, as known events.
fn read_known(events: &[Box<RawValue>]) -> Vec<cookie_agent_protocol::StoredEvent> {
    events
        .iter()
        .filter_map(|event| serde_json::from_str::<ClientEvent>(event.get()).ok())
        .filter_map(|event| event.into_known().ok())
        .collect()
}

impl ReplayPageWire {
    /// The page's events. An event whose type this build does not know, or
    /// whose payload it cannot read, is a [`ClientEvent`] with an unknown
    /// payload; one whose envelope it cannot read is dropped with a
    /// [`ClientDelivery::Diagnostic`].
    fn read(self, session_id: SessionId, deliveries: &Deliveries) -> ReplayPage {
        let count = self.events.len();
        let mut last_seq = None;
        let events = self
            .events
            .iter()
            .enumerate()
            .filter_map(|(index, event)| {
                match read_event(event, &self.spans) {
                    Ok(event) => {
                        if index + 1 == count {
                            last_seq = Some(event.seq);
                        }
                        Some(event)
                    }
                    Err(error) => {
                        let seq = event_seq(event);
                        if index + 1 == count {
                            last_seq = seq;
                        }
                        let _ = deliveries.send(ClientDelivery::Diagnostic {
                            message: format!(
                                "dropped an event of session {session_id} (seq {}) this client cannot read: {error}",
                                seq.map_or_else(|| "null".to_owned(), |seq| seq.to_string())
                            ),
                        });
                        None
                    }
                }
            })
            .collect();
        ReplayPage {
            events,
            last_seq,
            cut: self.cut,
            window: self.window.map(|window| ReplayWindow {
                header: read_known(&window.header),
                older_cursor: window.older_cursor,
                gap: window.gap,
            }),
        }
    }
}

/// One event of a history answer, with the display texts `spans`, the
/// answer's, names put back.
fn read_event(
    event: &RawValue,
    spans: &[cookie_agent_protocol::OutputSpan],
) -> Result<ClientEvent, String> {
    let seq = if spans.is_empty() {
        None
    } else {
        event_seq(event)
    };
    let own = match seq {
        Some(seq) => spans
            .iter()
            .filter(|span| span.seq == seq)
            .copied()
            .collect::<Vec<_>>(),
        None => Vec::new(),
    };
    if own.is_empty() {
        return serde_json::from_str(event.get()).map_err(|error| error.to_string());
    }
    let mut value = serde_json::from_str::<serde_json::Value>(event.get())
        .map_err(|error| error.to_string())?;
    cookie_agent_protocol::display_view::restore_output_spans(&mut value, &own)?;
    serde_json::from_value(value).map_err(|error| error.to_string())
}

/// The sequence of an event this client could not read, when its envelope
/// has one.
fn event_seq(event: &RawValue) -> Option<u64> {
    #[derive(Deserialize)]
    struct Seq {
        seq: Option<u64>,
    }
    serde_json::from_str::<Seq>(event.get())
        .ok()
        .and_then(|event| event.seq)
}

/// Checks that a message is exactly a response (an id with one of a result
/// or an error) or a notification (a method, maybe params, and no id).
fn validate_incoming(
    message: IncomingMessage<'_>,
) -> Result<IncomingMessage<'_>, serde_json::Error> {
    let valid = if message.id.is_some() {
        message.method.is_none()
            && message.params.is_none()
            && (message.result.is_some() != message.error.is_some())
    } else {
        message.method.is_some() && message.result.is_none() && message.error.is_none()
    };
    if valid {
        Ok(message)
    } else {
        Err(serde::de::Error::custom(
            "message is neither a JSON-RPC response nor a notification",
        ))
    }
}

/// What a replay page tells the replay loop: the cursor of the next page,
/// or `null` once the replay has ended.
fn replay_next(next: Option<u64>) -> Box<RawValue> {
    serde_json::value::to_raw_value(&next).expect("a cursor serializes")
}

/// Whether `replay` is still the attempt its session is fetching.
fn replay_is_current(subscription: &Subscription, replay: &ReplayRequest) -> bool {
    subscription.fetching
        && subscription.generation == replay.generation
        && subscription.active_attempt == replay.attempt
}

/// Hold one non-final page of the current attempt and return the cursor the
/// next page starts from, with the events held so far and how many the
/// view holds. A superseded attempt (or an empty page) gets its events
/// back, and the caller ends it as if this were the final page.
async fn hold_replay_page(
    replay: ReplayRequest,
    page: ReplayPage,
    subscriptions: &Arc<Mutex<HashMap<SessionId, Subscription>>>,
) -> Result<u64, Vec<ClientEvent>> {
    let ReplayPage {
        events,
        last_seq,
        cut,
        window: _,
    } = page;
    let Some(next) = last_seq else {
        return Err(events);
    };
    let mut subscriptions = subscriptions.lock().await;
    let Some(subscription) = subscriptions
        .get_mut(&replay.session_id)
        .filter(|subscription| replay_is_current(subscription, &replay))
    else {
        return Err(events);
    };
    if subscription.replay_pages_attempt != replay.attempt {
        subscription.replay_pages = Vec::new();
        subscription.replay_cut = Vec::new();
        subscription.replay_pages_attempt = replay.attempt;
    }
    subscription.replay_pages.extend(events);
    subscription.replay_cut.extend(cut);
    Ok(next)
}

async fn take_replay_pages(
    replay: ReplayRequest,
    subscriptions: &Arc<Mutex<HashMap<SessionId, Subscription>>>,
) -> (Vec<ClientEvent>, Vec<cookie_agent_protocol::CutOutput>) {
    let mut subscriptions = subscriptions.lock().await;
    match subscriptions.get_mut(&replay.session_id) {
        Some(subscription) if subscription.replay_pages_attempt == replay.attempt => (
            std::mem::take(&mut subscription.replay_pages),
            std::mem::take(&mut subscription.replay_cut),
        ),
        _ => (Vec::new(), Vec::new()),
    }
}

/// Records whether the final page of `replay` registered the live tail.
async fn note_live(
    replay: ReplayRequest,
    live: bool,
    subscriptions: &Arc<Mutex<HashMap<SessionId, Subscription>>>,
) {
    if let Some(subscription) = subscriptions.lock().await.get_mut(&replay.session_id) {
        subscription.live = live;
    }
}

/// `replay`, a resume the daemon answered with a tail, as the rebuild it is:
/// a new generation of the view, as recovery's full replay starts one.
async fn turn_into_rebuild(
    mut replay: ReplayRequest,
    subscriptions: &Arc<Mutex<HashMap<SessionId, Subscription>>>,
) -> ReplayRequest {
    let mut subscriptions = subscriptions.lock().await;
    if let Some(subscription) = subscriptions
        .get_mut(&replay.session_id)
        .filter(|subscription| replay_is_current(subscription, &replay))
    {
        subscription.generation += 1;
        subscription.rebuild = true;
        replay.generation = subscription.generation;
    }
    replay.rebuild = true;
    replay
}

/// Ends `replay` without delivering anything, if it is still the current
/// attempt.
async fn abort_stale_replay(
    replay: ReplayRequest,
    subscriptions: &Arc<Mutex<HashMap<SessionId, Subscription>>>,
) {
    let mut subscriptions = subscriptions.lock().await;
    if let Some(subscription) = subscriptions
        .get_mut(&replay.session_id)
        .filter(|subscription| replay_is_current(subscription, &replay))
    {
        subscription.abort_replay();
    }
}

async fn begin_replay(
    replay: ReplayRequest,
    events: Vec<ClientEvent>,
    history: Option<Box<ReplayHistory>>,
    subscriptions: &Arc<Mutex<HashMap<SessionId, Subscription>>>,
    deliveries: &Deliveries,
    recovery: &Arc<RecoveryQueue>,
) {
    let final_seq = {
        let mut subscriptions = subscriptions.lock().await;
        let Some(subscription) = subscriptions.get_mut(&replay.session_id) else {
            return;
        };
        if !replay_is_current(subscription, &replay) {
            return;
        }
        let final_seq = events
            .iter()
            .map(|event| event.seq)
            .max()
            .unwrap_or(subscription.cursor);
        subscription.final_timestamp = match events.last() {
            Some(last) => Some(last.timestamp),
            None => subscription.cursor_timestamp,
        };
        subscription.final_seq = final_seq;
        subscription.rebuild = replay.rebuild;
        final_seq
    };
    let _ = deliveries.send(ClientDelivery::ReplayStart {
        session_id: replay.session_id,
        generation: replay.generation,
        final_seq,
        rebuild: replay.rebuild,
        history,
    });
    for event in events {
        let _ = deliveries.send(match event.into_known() {
            Ok(event) => ClientDelivery::ReplayEvent {
                session_id: replay.session_id,
                generation: replay.generation,
                final_seq,
                event: Box::new(event),
            },
            Err(event) => ClientDelivery::UnknownEvent {
                event: Box::new(event),
                generation: replay.generation,
                replay_final_seq: Some(final_seq),
            },
        });
    }
    finish_ready_replay(replay.session_id, subscriptions, deliveries, recovery).await;
}

/// Delivers one live message. A durable event this build could not read is
/// delivered as [`ClientDelivery::UnknownEvent`]; live-only output it could
/// not read is dropped.
fn deliver_live(deliveries: &Deliveries, message: ClientSubscriptionMessage, generation: u64) {
    let message = match message {
        ClientSubscriptionMessage::Event { event } => {
            match std::sync::Arc::unwrap_or_clone(event).into_known() {
                Ok(event) => cookie_agent_protocol::EventSubscriptionMessage::Event {
                    event: std::sync::Arc::new(event),
                },
                Err(event) => {
                    let _ = deliveries.send(ClientDelivery::UnknownEvent {
                        event: Box::new(event),
                        generation,
                        replay_final_seq: None,
                    });
                    return;
                }
            }
        }
        ClientSubscriptionMessage::Transient { event } => {
            let event = std::sync::Arc::unwrap_or_clone(event);
            let cookie_agent_protocol::Open::Known(payload) = event.payload else {
                return;
            };
            cookie_agent_protocol::EventSubscriptionMessage::Transient {
                event: std::sync::Arc::new(cookie_agent_protocol::TransientEvent {
                    session_id: event.session_id,
                    run_id: event.run_id,
                    after_seq: event.after_seq,
                    timestamp: event.timestamp,
                    payload,
                }),
            }
        }
        ClientSubscriptionMessage::Gap {
            session_id,
            last_delivered_seq,
        } => cookie_agent_protocol::EventSubscriptionMessage::Gap {
            session_id,
            last_delivered_seq,
        },
        ClientSubscriptionMessage::Rewound {
            session_id,
            through_seq,
        } => cookie_agent_protocol::EventSubscriptionMessage::Rewound {
            session_id,
            through_seq,
        },
    };
    let _ = deliveries.send(ClientDelivery::Live {
        message: Box::new(message),
        generation,
    });
}

async fn route_live(
    message: ClientSubscriptionMessage,
    deliveries: &Deliveries,
    subscriptions: &Arc<Mutex<HashMap<SessionId, Subscription>>>,
    recovery: &Arc<RecoveryQueue>,
) {
    let session_id = match &message {
        ClientSubscriptionMessage::Event { event } => event.session_id,
        ClientSubscriptionMessage::Transient { event } => event.session_id,
        ClientSubscriptionMessage::Gap { session_id, .. }
        | ClientSubscriptionMessage::Rewound { session_id, .. } => *session_id,
    };
    let publish;
    let mut recover = None;
    {
        let mut subscriptions = subscriptions.lock().await;
        let subscription = subscriptions.entry(session_id).or_default();
        if subscription.closed {
            return;
        }
        let generation = subscription.generation;
        if subscription.fetching {
            match message {
                ClientSubscriptionMessage::Gap { .. } => {
                    subscription.recovery_requested =
                        Some(subscription.recovery_requested.unwrap_or(false));
                }
                // The replay in flight may already hold removed events.
                ClientSubscriptionMessage::Rewound { .. } => {
                    subscription.recovery_requested = Some(true);
                }
                _ => {}
            }
            subscription.buffered.push((message, generation));
            return;
        }
        match &message {
            ClientSubscriptionMessage::Event { event } if event.seq > subscription.cursor + 1 => {
                recover = Some((false, Some(session_id)));
            }
            ClientSubscriptionMessage::Event { event } if event.seq == subscription.cursor + 1 => {
                subscription.cursor = event.seq;
                subscription.cursor_timestamp = Some(event.timestamp);
            }
            ClientSubscriptionMessage::Gap {
                last_delivered_seq, ..
            } => {
                if *last_delivered_seq != subscription.cursor {
                    subscription.cursor_timestamp = None;
                }
                subscription.cursor = *last_delivered_seq;
                recover = Some((false, Some(session_id)));
            }
            // Later appends reuse the removed sequence numbers, so they
            // follow on from the cut while a full replay rebuilds the view.
            ClientSubscriptionMessage::Rewound { through_seq, .. } => {
                if *through_seq < subscription.cursor {
                    subscription.cursor = *through_seq;
                    subscription.cursor_timestamp = None;
                }
                recover = Some((true, Some(session_id)));
            }
            // Live-only output belongs right after the durable event it
            // follows. Anywhere else it is stale or outruns a durable event
            // this view has not seen yet, and nothing can replay it.
            ClientSubscriptionMessage::Transient { event }
                if event.after_seq != subscription.cursor =>
            {
                return;
            }
            _ => {}
        }
        publish = (message, generation);
    }
    deliver_live(deliveries, publish.0, publish.1);
    if let Some((full, session)) = recover {
        Client::schedule_recovery_queue(recovery, full, session);
    }
}

async fn finish_ready_replay(
    session_id: SessionId,
    subscriptions: &Arc<Mutex<HashMap<SessionId, Subscription>>>,
    deliveries: &Deliveries,
    recovery: &Arc<RecoveryQueue>,
) {
    let (generation, final_seq, buffered, recovery_requested, tail_has_gap) = {
        let mut subscriptions = subscriptions.lock().await;
        let Some(subscription) = subscriptions.get_mut(&session_id) else {
            return;
        };
        if !subscription.fetching {
            return;
        }
        subscription.fetching = false;
        // Durable events the replay already covered are dropped, and so is
        // live-only output that does not directly follow the durable event
        // it was published after.
        let mut cursor = subscription.final_seq;
        let mut cursor_timestamp = subscription.final_timestamp;
        let mut tail_has_gap = false;
        let mut buffered = std::mem::take(&mut subscription.buffered);
        buffered.retain(|(message, _)| match message {
            ClientSubscriptionMessage::Event { event } if event.seq <= cursor => false,
            ClientSubscriptionMessage::Event { event } if event.seq == cursor + 1 => {
                cursor = event.seq;
                cursor_timestamp = Some(event.timestamp);
                true
            }
            ClientSubscriptionMessage::Transient { event } => {
                !tail_has_gap && event.after_seq == cursor
            }
            ClientSubscriptionMessage::Event { .. }
            | ClientSubscriptionMessage::Gap { .. }
            | ClientSubscriptionMessage::Rewound { .. } => {
                tail_has_gap = true;
                true
            }
        });
        subscription.cursor = cursor;
        subscription.cursor_timestamp = cursor_timestamp;
        (
            subscription.generation,
            subscription.final_seq,
            buffered,
            subscription.recovery_requested.take(),
            tail_has_gap,
        )
    };
    let _ = deliveries.send(ClientDelivery::ReplayEnd {
        session_id,
        generation,
        final_seq,
    });
    for (message, generation) in buffered {
        deliver_live(deliveries, message, generation);
    }
    if let Some(full) = recovery_requested.or(tail_has_gap.then_some(false)) {
        Client::schedule_recovery_queue(recovery, full, (!full).then_some(session_id));
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
