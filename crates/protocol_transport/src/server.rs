use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};
use tokio::sync::{Semaphore, mpsc, watch};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroize as _;

use cookie_agent_protocol::{
    ApprovalListParams, ApprovalListResult, ApprovalRespondParams, ApprovalRespondResult,
    ClientHello, ClientRenameId, DaemonPhase, DaemonStatus, ErrorResponse, EventOrigin,
    EventSubscriptionMessage, EventsSubscribeParams, EventsSubscribeResult, JsonRpcError,
    JsonRpcId, JsonRpcVersion, McpAuthBeginParams, McpAuthBeginResult, McpAuthCancelParams,
    McpAuthCancelResult, McpAuthCompleteParams, McpAuthCompleteResult, McpServerAddParams,
    McpServerEditParams, McpServerListParams, McpServerListResult, McpServerMutationResult,
    McpServerNameParams, McpServerPersistParams, McpServerReconnectParams,
    McpServerSetEnabledParams, MessageFrame, Notification, NotificationRef, ProviderConnectParams,
    ProviderConnectResult, ProviderDisconnectParams, ProviderDisconnectResult, Request, Response,
    RunCancelParams, RunCancelResult, RunStartParams, RunStartResult, RunSteerParams,
    RunSteerResult, RuntimeSnapshotGetParams, RuntimeSnapshotResult, ServerHello,
    SessionChildrenParams, SessionChildrenResult, SessionCompactParams, SessionCompactResult,
    SessionCreateParams, SessionCreateResult, SessionForkParams, SessionForkResult,
    SessionGetParams, SessionGetResult, SessionGoalGetParams, SessionGoalGetResult,
    SessionGoalLifecycleParams, SessionGoalLifecycleResult, SessionGoalSetParams,
    SessionGoalSetResult, SessionId, SessionListParams, SessionListResult,
    SessionPermissionClearParams, SessionPermissionGetParams, SessionPermissionGetResult,
    SessionPermissionMutationResult, SessionPermissionPreviewParams,
    SessionPermissionPreviewResult, SessionPermissionSetParams, SessionProducersParams,
    SessionProducersResult, SessionRenameChange, SessionRenameParams, SessionRenameResult,
    SessionResumeParams, SessionResumeResult, SessionRevertParams, SessionRevertResult,
    SessionSetPermissionModeParams, SessionSetPermissionModeResult, SessionTitle,
    SessionTreeParams, SessionTreeResult, SessionTreeUsageResult, SessionUsageParams,
    SessionUsageResult, SkillsGetParams, SkillsGetResult, SkillsListParams, SkillsListResult,
    Transport, TransportError,
};

const OUTBOUND_QUEUE_CAPACITY: usize = 512;
/// What one connection's queue may hold in bytes. Frames carry whole tool
/// results, so a client that stopped reading could pin a lot in 512 of them.
/// Past this a sender waits, as it does at the frame limit; a session's live
/// tail then falls behind and reports a gap.
const OUTBOUND_QUEUE_BYTES: usize = 8 * 1024 * 1024;
const MAX_RAW_RENAME_PARAMS_BYTES: usize = 4 * 1024;

/// Requests one connection may have in flight at once. At the limit the
/// server stops reading until one finishes, which backpressures the client.
const MAX_IN_FLIGHT_REQUESTS: usize = 64;

/// Source of [`ServerContext::connection_id`].
static NEXT_CONNECTION_ID: AtomicU64 = AtomicU64::new(1);

/// Per-connection facilities available to a server implementation.
#[derive(Clone)]
pub struct ServerContext {
    connection_id: u64,
    /// The origin derived from the handshake's client identity.
    client_origin: Arc<std::sync::OnceLock<EventOrigin>>,
    /// The client's protocol version, from the handshake.
    client_version: Arc<std::sync::OnceLock<cookie_agent_protocol::SemVer>>,
    /// Serialized frames, written to the transport in queue order.
    notifications: mpsc::Sender<String>,
    /// The room left in the queue in bytes.
    queued: OutboundBytes,
    shutdown: CancellationToken,
    subscribed_sessions: Arc<Mutex<HashSet<SessionId>>>,
    /// The task forwarding each session's live tail on this connection.
    session_tails: Arc<Mutex<HashMap<SessionId, tokio::task::JoinHandle<()>>>>,
    /// Opens once the response of the request this context was handed to has
    /// been queued. `None` for connection-scoped contexts.
    response_sent: Option<CancellationToken>,
    /// What limits this connection, when it is not the owner's.
    guard: Option<Arc<dyn ConnectionGuard>>,
}

/// A budget of bytes for a connection's queue: what a frame takes as it is
/// queued comes back once it is written.
#[derive(Clone)]
struct OutboundBytes {
    room: Arc<Semaphore>,
    budget: usize,
}

impl OutboundBytes {
    fn new(budget: usize) -> Self {
        Self {
            room: Arc::new(Semaphore::new(budget)),
            budget,
        }
    }

    /// What `frame` takes of the budget: a frame larger than all of it takes
    /// all of it, and goes when the queue is empty.
    fn cost(&self, frame: &str) -> u32 {
        u32::try_from(frame.len().min(self.budget)).unwrap_or(u32::MAX)
    }

    async fn take(&self, frame: &str) {
        if let Ok(permit) = self.room.acquire_many(self.cost(frame)).await {
            permit.forget();
        }
    }

    fn give_back(&self, frame: &str) {
        self.room.add_permits(self.cost(frame) as usize);
    }
}

impl ServerContext {
    fn new(
        notifications: mpsc::Sender<String>,
        shutdown: CancellationToken,
        guard: Option<Arc<dyn ConnectionGuard>>,
    ) -> Self {
        Self::with_queue_bytes(
            notifications,
            OutboundBytes::new(OUTBOUND_QUEUE_BYTES),
            shutdown,
            guard,
        )
    }

    fn with_queue_bytes(
        notifications: mpsc::Sender<String>,
        queued: OutboundBytes,
        shutdown: CancellationToken,
        guard: Option<Arc<dyn ConnectionGuard>>,
    ) -> Self {
        Self {
            connection_id: NEXT_CONNECTION_ID.fetch_add(1, Ordering::Relaxed),
            client_origin: Arc::new(std::sync::OnceLock::new()),
            client_version: Arc::new(std::sync::OnceLock::new()),
            notifications,
            queued,
            shutdown,
            subscribed_sessions: Arc::new(Mutex::new(HashSet::new())),
            session_tails: Arc::new(Mutex::new(HashMap::new())),
            response_sent: None,
            guard,
        }
    }

    /// This connection's identity, unique within the process. A server
    /// keys the live tail it registers for a session by it, so that a
    /// connection holds at most one tail per session.
    #[must_use]
    pub fn connection_id(&self) -> u64 {
        self.connection_id
    }

    /// The origin stamped on events this connection's requests cause,
    /// derived from the client identity sent in the handshake. Requests run
    /// only after the handshake, so it is always set when a request sees it.
    #[must_use]
    pub fn client_origin(&self) -> EventOrigin {
        self.client_origin
            .get()
            .cloned()
            .expect("requests run only after the handshake set the client origin")
    }

    /// Records the handshake identity and version. A repeated handshake
    /// keeps the first. A client that reads the daemon's status gets
    /// `status` with it.
    fn hello(
        &self,
        hello: &ClientHello,
        about: &About,
        status: Option<DaemonStatus>,
    ) -> ServerHello {
        let origin = self
            .client_origin
            .get_or_init(|| match &self.guard {
                Some(guard) => guard.origin(hello),
                None => hello.client.origin(),
            })
            .clone();
        let _ = self.client_version.set(hello.protocol_version);
        let answer = ServerHello {
            protocol_version: cookie_agent_protocol::CLIENT_PROTOCOL_VERSION,
            engine_version: about.engine_version.clone(),
            origin,
            machine_id: cookie_agent_protocol::paths::machine_id(),
            features: Vec::new(),
            status: status
                .filter(|_| cookie_agent_protocol::reads_daemon_status(hello.protocol_version)),
            page_url: about.page_url.clone(),
            page_ticket: about.page_ticket.clone(),
            share_url: about.share_url.clone(),
            default_permission_mode: about.default_permission_mode,
            guest: None,
        };
        match &self.guard {
            Some(guard) => guard.hello(answer),
            None => answer,
        }
    }

    /// What this connection's client receives of display blocks: the
    /// kinds its version includes (`docs/site/specs/compatibility-v1.md`
    /// section 12.4).
    #[must_use]
    pub fn display_audience(&self) -> cookie_agent_protocol::DisplayAudience {
        cookie_agent_protocol::DisplayAudience::new(self.client_version())
    }

    /// The client protocol version the client sent in its handshake: the
    /// daemon sends only what this version includes. Requests run only after
    /// the handshake, so it is set whenever a request sees it.
    #[must_use]
    pub fn client_version(&self) -> cookie_agent_protocol::SemVer {
        self.client_version
            .get()
            .copied()
            .unwrap_or(cookie_agent_protocol::CLIENT_PROTOCOL_VERSION)
    }

    /// Forward a session's live tail to this connection as
    /// `events.subscription` notifications until the tail or the connection
    /// ends.
    ///
    /// The connection holds one tail per session, so the producer must have
    /// closed any tail this one replaces (see [`Self::connection_id`]): the
    /// messages that tail still holds are forwarded first, then this one's,
    /// keeping the connection in publication order. Two tails of one session
    /// would each carry every message, and live-only output, which has no
    /// sequence to de-duplicate by, would reach the client twice.
    pub fn forward_session_tail(
        &self,
        session_id: SessionId,
        mut receiver: mpsc::Receiver<EventSubscriptionMessage>,
    ) {
        let mut tails = self
            .session_tails
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let replaced = tails.remove(&session_id);
        let context = self.clone();
        let forwarder = tokio::spawn(async move {
            if let Some(replaced) = replaced {
                let _ = replaced.await;
            }
            let shutdown = context.shutdown();
            loop {
                let message = tokio::select! {
                    () = shutdown.cancelled() => return,
                    message = receiver.recv() => match message {
                        Some(message) => message,
                        None => return,
                    },
                };
                let message = context.display_audience().message(message);
                if context
                    .notify("events.subscription", &message)
                    .await
                    .is_err()
                {
                    return;
                }
            }
        });
        tails.insert(session_id, forwarder);
    }

    /// Emit one JSON-RPC notification in connection order.
    ///
    /// A notification from work a request started (for example a live tail
    /// registered by `events.subscribe`) is held until that request's
    /// response is queued, so the client never sees the tail before the
    /// snapshot it continues.
    ///
    /// The notification is serialized once, straight to its frame text.
    pub async fn notify<T: Serialize + ?Sized>(
        &self,
        method: &str,
        params: &T,
    ) -> Result<(), TransportError> {
        let notification = NotificationRef::new(method, params).to_text()?;
        if let Some(response_sent) = &self.response_sent {
            tokio::select! {
                () = self.shutdown.cancelled() => return Err(TransportError::Closed),
                () = response_sent.cancelled() => {}
            }
        }
        tokio::select! {
                    () = self.shutdown.cancelled() => Err(TransportError::Closed),
        result = self.queue(notification) => result.map_err(|_| TransportError::Closed),
                }
    }

    /// Queues `frame` once the queue has room for it.
    async fn queue(&self, frame: String) -> Result<(), mpsc::error::SendError<String>> {
        self.queued.take(&frame).await;
        self.notifications.send(frame).await
    }

    fn for_request(&self) -> (Self, CancellationToken) {
        let response_sent = CancellationToken::new();
        (
            Self {
                response_sent: Some(response_sent.clone()),
                ..self.clone()
            },
            response_sent,
        )
    }

    /// A cancellation token scoped to this protocol connection.
    #[must_use]
    pub fn shutdown(&self) -> CancellationToken {
        self.shutdown.clone()
    }

    /// Marks a session as authorized for connection-scoped live notifications.
    pub fn register_session_subscription(&self, session_id: SessionId) {
        self.subscribed_sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(session_id);
    }

    /// Stops this connection's live tail for a session: no further
    /// `events.subscription` or plugin notification for it is sent. Returns
    /// whether the connection was subscribed.
    pub fn unregister_session_subscription(&self, session_id: SessionId) -> bool {
        if let Some(forwarder) = self
            .session_tails
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&session_id)
        {
            forwarder.abort();
        }
        self.subscribed_sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&session_id)
    }

    /// The sessions this connection is subscribed to.
    #[must_use]
    pub fn subscribed_sessions(&self) -> Vec<SessionId> {
        self.subscribed_sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .copied()
            .collect()
    }

    /// Returns whether this connection has successfully subscribed to the session.
    #[must_use]
    pub fn is_session_subscribed(&self, session_id: SessionId) -> bool {
        self.subscribed_sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(&session_id)
    }
}

#[cfg(feature = "test-support")]
#[doc(hidden)]
#[must_use]
pub fn test_server_context() -> (ServerContext, mpsc::Receiver<String>) {
    let (notifications, receiver) = mpsc::channel(OUTBOUND_QUEUE_CAPACITY);
    // Its reader gives nothing back, so nothing limits what a test queues.
    (
        ServerContext::with_queue_bytes(
            notifications,
            OutboundBytes::new(Semaphore::MAX_PERMITS.min(u32::MAX as usize)),
            CancellationToken::new(),
            None,
        ),
        receiver,
    )
}

/// Server end of the protocol contract after session-level validation.
/// What limits a connection that is not the owner's, one that came through
/// a conversation share (`docs/site/specs/conversation-shares.md` section
/// 5). The connection loop asks it before anything reaches the server and
/// before anything queued reaches the client.
#[async_trait]
pub trait ConnectionGuard: Send + Sync + 'static {
    /// The origin stamped on what the connection causes, whatever identity
    /// its client presents.
    fn origin(&self, hello: &ClientHello) -> EventOrigin;

    /// The handshake's answer as this connection gets it.
    fn hello(&self, hello: ServerHello) -> ServerHello;

    /// Whether a request may run; the fault answers it when it may not.
    async fn admit(&self, method: &str, params: Option<&Value>) -> Result<(), ServerFault>;

    /// Whether a notification may reach the client.
    fn notify(&self, method: &str, params: Option<&RawValue>) -> bool;
}

/// Whether a queued frame may go out on a guarded connection: replies to its
/// own requests do, and notifications as its guard says. A frame that cannot
/// be read stays in.
fn frame_passes(guard: Option<&dyn ConnectionGuard>, frame: &str) -> bool {
    #[derive(Deserialize)]
    struct Envelope<'a> {
        #[serde(borrow, default)]
        method: Option<&'a str>,
        #[serde(borrow, default)]
        params: Option<&'a RawValue>,
    }
    let Some(guard) = guard else {
        return true;
    };
    match serde_json::from_str::<Envelope<'_>>(frame) {
        Ok(Envelope {
            method: Some(method),
            params,
        }) => guard.notify(method, params),
        Ok(Envelope { method: None, .. }) => true,
        Err(_) => false,
    }
}

#[async_trait]
pub trait ServerProtocol: Send + Sync + 'static {
    /// Called after the handshake response has been sent.
    async fn connected(&self, _context: ServerContext) {}

    /// The daemon's status, which the handshake, `daemon.status`, and its
    /// notification report; `None` for a server that is always ready.
    fn status(&self) -> Option<watch::Receiver<DaemonStatus>> {
        None
    }

    /// The daemon's own version, which the handshake reports.
    fn engine_version(&self) -> String {
        env!("CARGO_PKG_VERSION").to_owned()
    }

    /// Where the daemon's web page can be reached, which the handshake
    /// reports (client protocol 1.67.0); `None` when it is not configured.
    fn page_url(&self) -> Option<String> {
        None
    }

    /// What the web page stores in its `cookie_page_ticket` cookie to open
    /// plugin pages (client protocol 1.80.0); `None` when the daemon does
    /// not serve them.
    fn page_ticket(&self) -> Option<String> {
        None
    }

    /// The base of the daemon's share links (client protocol 1.86.0);
    /// `None` when it has none configured.
    fn share_url(&self) -> Option<String> {
        None
    }

    /// The mode a new session tree starts in when `session.create` names
    /// none (client protocol 1.100.0); `None` when the daemon does not say.
    fn default_permission_mode(&self) -> Option<cookie_agent_protocol::PermissionMode> {
        None
    }

    /// What the handshake says about the daemon.
    fn about(&self) -> About {
        About {
            engine_version: self.engine_version(),
            page_url: self.page_url(),
            page_ticket: self.page_ticket(),
            share_url: self.share_url(),
            default_permission_mode: self.default_permission_mode(),
        }
    }

    async fn create_session(
        &self,
        params: SessionCreateParams,
    ) -> Result<SessionCreateResult, ServerFault>;
    async fn list_sessions(
        &self,
        params: SessionListParams,
    ) -> Result<SessionListResult, ServerFault>;
    async fn get_session(&self, params: SessionGetParams) -> Result<SessionGetResult, ServerFault>;
    /// Returns the root session's current goal, if any.
    ///
    /// Implementations must reject child sessions. Goal access is root-only and
    /// is not a configurable permission surface.
    async fn get_session_goal(
        &self,
        params: SessionGoalGetParams,
    ) -> Result<SessionGoalGetResult, ServerFault>;
    /// Activates a user-owned goal on a root session.
    ///
    /// Implementations must reject child sessions and must reject activation
    /// while the current goal is active or paused. This user RPC must not be
    /// reused as a model/tool mutation path.
    async fn set_session_goal(
        &self,
        params: SessionGoalSetParams,
        context: &ServerContext,
    ) -> Result<SessionGoalSetResult, ServerFault>;
    /// Applies a user-owned lifecycle transition to a root session goal.
    ///
    /// Implementations must reject child sessions, terminal goals, mismatched
    /// goal IDs, and stale `expected_revision` values. This user RPC must not be
    /// exposed to model tools.
    async fn change_session_goal_lifecycle(
        &self,
        params: SessionGoalLifecycleParams,
        context: &ServerContext,
    ) -> Result<SessionGoalLifecycleResult, ServerFault>;
    /// Returns the runtime-only producer registry for the requested session.
    async fn session_producers(
        &self,
        params: SessionProducersParams,
    ) -> Result<SessionProducersResult, ServerFault>;
    async fn session_usage(
        &self,
        params: SessionUsageParams,
    ) -> Result<SessionUsageResult, ServerFault>;
    async fn session_tree_usage(
        &self,
        params: SessionUsageParams,
    ) -> Result<SessionTreeUsageResult, ServerFault>;
    async fn session_children(
        &self,
        params: SessionChildrenParams,
    ) -> Result<SessionChildrenResult, ServerFault>;
    async fn session_tree(
        &self,
        params: SessionTreeParams,
    ) -> Result<SessionTreeResult, ServerFault>;
    async fn resume_session(
        &self,
        params: SessionResumeParams,
    ) -> Result<SessionResumeResult, ServerFault>;
    async fn rename_session(
        &self,
        params: SessionRenameParams,
        context: &ServerContext,
    ) -> Result<SessionRenameResult, ServerFault>;
    async fn set_permission_mode(
        &self,
        params: SessionSetPermissionModeParams,
        context: &ServerContext,
    ) -> Result<SessionSetPermissionModeResult, ServerFault>;
    async fn get_session_permissions(
        &self,
        params: SessionPermissionGetParams,
    ) -> Result<SessionPermissionGetResult, ServerFault>;
    /// A session's tool groups and skills with their states.
    async fn get_session_tools(
        &self,
        _params: cookie_agent_protocol::SessionToolsGetParams,
    ) -> Result<cookie_agent_protocol::SessionToolsGetResult, ServerFault> {
        Err(ServerFault::method_not_found(
            cookie_agent_protocol::SESSION_TOOLS_GET_METHOD,
        ))
    }
    /// What a runtime capability brings at a workspace.
    async fn runtime_groups(
        &self,
        _params: cookie_agent_protocol::RuntimeGroupsParams,
    ) -> Result<cookie_agent_protocol::RuntimeGroupsResult, ServerFault> {
        Err(ServerFault::method_not_found(
            cookie_agent_protocol::RUNTIMES_GROUPS_METHOD,
        ))
    }
    /// Replaces a session's tool group and skill choices.
    async fn set_session_tools(
        &self,
        _params: cookie_agent_protocol::SessionToolsSetParams,
        _context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SessionToolsGetResult, ServerFault> {
        Err(ServerFault::method_not_found(
            cookie_agent_protocol::SESSION_TOOLS_SET_METHOD,
        ))
    }
    async fn set_session_permission(
        &self,
        params: SessionPermissionSetParams,
        context: &ServerContext,
    ) -> Result<SessionPermissionMutationResult, ServerFault>;
    async fn clear_session_permission(
        &self,
        params: SessionPermissionClearParams,
        context: &ServerContext,
    ) -> Result<SessionPermissionMutationResult, ServerFault>;
    async fn preview_session_permissions(
        &self,
        params: SessionPermissionPreviewParams,
    ) -> Result<SessionPermissionPreviewResult, ServerFault>;
    async fn list_skills(&self, params: SkillsListParams) -> Result<SkillsListResult, ServerFault>;
    async fn get_skill(&self, params: SkillsGetParams) -> Result<SkillsGetResult, ServerFault>;
    /// Refreshes the official skills now.
    async fn update_skills(
        &self,
        params: cookie_agent_protocol::SkillsUpdateParams,
    ) -> Result<cookie_agent_protocol::SkillsUpdateResult, ServerFault>;
    /// Refreshes the official agents now.
    async fn update_agents(
        &self,
        params: cookie_agent_protocol::AgentsUpdateParams,
    ) -> Result<cookie_agent_protocol::AgentsUpdateResult, ServerFault>;
    /// Every agent document with where it comes from.
    async fn agent_documents(
        &self,
        params: cookie_agent_protocol::AgentsDocumentsParams,
    ) -> Result<cookie_agent_protocol::AgentsDocumentsResult, ServerFault>;
    /// Starts the user's document of an agent, inheriting the official one.
    async fn customize_agent(
        &self,
        params: cookie_agent_protocol::AgentDocumentParams,
    ) -> Result<cookie_agent_protocol::AgentDocumentResult, ServerFault>;
    /// Turns an agent on or off in the user's document.
    async fn set_agent_enabled(
        &self,
        params: cookie_agent_protocol::AgentsSetEnabledParams,
    ) -> Result<cookie_agent_protocol::AgentDocumentResult, ServerFault>;
    /// Deletes the user's document of an agent.
    async fn reset_agent(
        &self,
        params: cookie_agent_protocol::AgentDocumentParams,
    ) -> Result<cookie_agent_protocol::AgentDocumentResult, ServerFault>;
    /// Copies an official agent whole into the user's documents.
    async fn replace_agent(
        &self,
        params: cookie_agent_protocol::AgentDocumentParams,
    ) -> Result<cookie_agent_protocol::AgentDocumentResult, ServerFault>;
    /// An agent document after every `inherit`, for reading.
    async fn resolved_agent(
        &self,
        params: cookie_agent_protocol::AgentsResolvedParams,
    ) -> Result<cookie_agent_protocol::AgentsResolvedResult, ServerFault>;
    async fn compact_session(
        &self,
        params: SessionCompactParams,
        context: &ServerContext,
    ) -> Result<SessionCompactResult, ServerFault>;
    async fn cancel_compaction(
        &self,
        params: cookie_agent_protocol::SessionCompactCancelParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SessionCompactCancelResult, ServerFault>;
    async fn resume_held_session(
        &self,
        params: cookie_agent_protocol::SessionHeldResumeParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SessionHeldResumeResult, ServerFault>;
    async fn revert_session(
        &self,
        params: SessionRevertParams,
        context: &ServerContext,
    ) -> Result<SessionRevertResult, ServerFault>;
    async fn delete_session(
        &self,
        params: cookie_agent_protocol::SessionDeleteParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SessionDeleteResult, ServerFault>;
    async fn fork_session(
        &self,
        params: SessionForkParams,
        context: &ServerContext,
    ) -> Result<SessionForkResult, ServerFault>;
    async fn start_run(
        &self,
        params: RunStartParams,
        context: &ServerContext,
    ) -> Result<RunStartResult, ServerFault>;
    async fn steer_run(
        &self,
        params: RunSteerParams,
        context: &ServerContext,
    ) -> Result<RunSteerResult, ServerFault>;
    async fn select_model(
        &self,
        params: cookie_agent_protocol::SessionSelectModelParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SessionSelectModelResult, ServerFault>;
    async fn unsubscribe_events(
        &self,
        params: cookie_agent_protocol::EventsUnsubscribeParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::EventsUnsubscribeResult, ServerFault>;
    async fn submit_input(
        &self,
        params: cookie_agent_protocol::SessionSubmitInputParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SessionSubmitInputResult, ServerFault>;
    async fn recall_input(
        &self,
        params: cookie_agent_protocol::SessionRecallInputParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SessionRecallInputResult, ServerFault>;
    async fn cancel_run(
        &self,
        params: RunCancelParams,
        context: &ServerContext,
    ) -> Result<RunCancelResult, ServerFault>;
    async fn subscribe_events(
        &self,
        params: EventsSubscribeParams,
        context: &ServerContext,
    ) -> Result<EventsSubscribeResult, ServerFault>;
    /// Older history of a session without a live tail (client protocol
    /// 1.59.0).
    async fn events_page(
        &self,
        params: cookie_agent_protocol::EventsPageParams,
    ) -> Result<cookie_agent_protocol::EventsPageResult, ServerFault>;
    /// One stored event, whole (client protocol 1.59.0).
    async fn read_event(
        &self,
        params: cookie_agent_protocol::EventReadParams,
    ) -> Result<cookie_agent_protocol::EventReadResult, ServerFault>;
    async fn respond_approval(
        &self,
        params: ApprovalRespondParams,
        context: &ServerContext,
    ) -> Result<ApprovalRespondResult, ServerFault>;
    async fn list_approvals(
        &self,
        params: ApprovalListParams,
    ) -> Result<ApprovalListResult, ServerFault>;
    /// Answers a question an agent asked the user.
    async fn respond_elicitation(
        &self,
        params: cookie_agent_protocol::ElicitationRespondParams,
    ) -> Result<cookie_agent_protocol::ElicitationRespondResult, ServerFault>;
    async fn begin_mcp_auth(
        &self,
        params: McpAuthBeginParams,
    ) -> Result<McpAuthBeginResult, ServerFault>;
    async fn complete_mcp_auth(
        &self,
        params: McpAuthCompleteParams,
    ) -> Result<McpAuthCompleteResult, ServerFault>;
    async fn cancel_mcp_auth(
        &self,
        params: McpAuthCancelParams,
    ) -> Result<McpAuthCancelResult, ServerFault>;
    /// Attaches a runtime to a session with no active run.
    async fn attach_runtime(
        &self,
        params: cookie_agent_protocol::SessionRuntimeAttachParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SessionRuntimeAttachResult, ServerFault>;
    /// Detaches a runtime from a session with no active run.
    async fn detach_runtime(
        &self,
        params: cookie_agent_protocol::SessionRuntimeDetachParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SessionRuntimeDetachResult, ServerFault>;
    /// Lists runtime templates and instances.
    async fn list_runtimes(
        &self,
        params: cookie_agent_protocol::RuntimesListParams,
    ) -> Result<cookie_agent_protocol::RuntimesListResult, ServerFault>;
    /// Lists the runtimes one session works on.
    async fn list_session_runtimes(
        &self,
        params: cookie_agent_protocol::SessionRuntimesListParams,
    ) -> Result<cookie_agent_protocol::RuntimesListResult, ServerFault>;
    /// Retries a runtime instance now.
    async fn reconnect_runtime(
        &self,
        params: cookie_agent_protocol::RuntimesReconnectParams,
    ) -> Result<cookie_agent_protocol::RuntimesReconnectResult, ServerFault>;
    /// Connects a runtime the daemon starts (client protocol 1.55.0).
    async fn connect_runtime(
        &self,
        params: cookie_agent_protocol::RuntimesConnectParams,
    ) -> Result<cookie_agent_protocol::RuntimesConnectResult, ServerFault>;
    /// Disconnects a runtime the daemon starts (client protocol 1.55.0).
    async fn disconnect_runtime(
        &self,
        params: cookie_agent_protocol::RuntimesConnectParams,
    ) -> Result<cookie_agent_protocol::RuntimesConnectResult, ServerFault>;
    /// A runtime's ACP agent declarations (client protocol 1.37.0).
    async fn list_runtime_agents(
        &self,
        _params: cookie_agent_protocol::RuntimesAgentsListParams,
    ) -> Result<cookie_agent_protocol::RuntimesAgentsResult, ServerFault> {
        Err(ServerFault::from_error(
            cookie_agent_protocol::errors::UNKNOWN_METHOD
                .error()
                .build(),
        ))
    }
    /// Adds or replaces one of a runtime's ACP agent declarations.
    async fn set_runtime_agent(
        &self,
        _params: cookie_agent_protocol::RuntimesAgentsSetParams,
    ) -> Result<cookie_agent_protocol::RuntimesAgentsResult, ServerFault> {
        Err(ServerFault::from_error(
            cookie_agent_protocol::errors::UNKNOWN_METHOD
                .error()
                .build(),
        ))
    }
    /// Removes one of a runtime's ACP agent declarations.
    async fn remove_runtime_agent(
        &self,
        _params: cookie_agent_protocol::RuntimesAgentsRemoveParams,
    ) -> Result<cookie_agent_protocol::RuntimesAgentsResult, ServerFault> {
        Err(ServerFault::from_error(
            cookie_agent_protocol::errors::UNKNOWN_METHOD
                .error()
                .build(),
        ))
    }
    /// Renames one of a runtime's ACP agent declarations.
    async fn rename_runtime_agent(
        &self,
        _params: cookie_agent_protocol::RuntimesAgentsRenameParams,
    ) -> Result<cookie_agent_protocol::RuntimesAgentsRenameResult, ServerFault> {
        Err(ServerFault::from_error(
            cookie_agent_protocol::errors::UNKNOWN_METHOD
                .error()
                .build(),
        ))
    }
    /// Lists the machines.
    async fn list_machines(
        &self,
        params: cookie_agent_protocol::MachinesListParams,
    ) -> Result<cookie_agent_protocol::MachinesListResult, ServerFault>;
    /// Renames a machine and moves its memory folder.
    async fn rename_machine(
        &self,
        params: cookie_agent_protocol::MachinesRenameParams,
    ) -> Result<cookie_agent_protocol::MachinesListResult, ServerFault>;
    /// Pins a runtime ID to a machine.
    async fn assign_machine(
        &self,
        params: cookie_agent_protocol::MachinesAssignParams,
    ) -> Result<cookie_agent_protocol::MachinesListResult, ServerFault>;
    /// Removes a runtime's pin.
    async fn unassign_machine(
        &self,
        params: cookie_agent_protocol::MachinesUnassignParams,
    ) -> Result<cookie_agent_protocol::MachinesListResult, ServerFault>;
    /// Merges one machine into another.
    async fn merge_machines(
        &self,
        params: cookie_agent_protocol::MachinesMergeParams,
    ) -> Result<cookie_agent_protocol::MachinesListResult, ServerFault>;
    /// Removes an unused machine.
    async fn forget_machine(
        &self,
        params: cookie_agent_protocol::MachinesForgetParams,
    ) -> Result<cookie_agent_protocol::MachinesListResult, ServerFault>;
    /// Drops the record of a runtime that is not connected.
    async fn forget_machine_runtime(
        &self,
        params: cookie_agent_protocol::MachinesForgetRuntimeParams,
    ) -> Result<cookie_agent_protocol::MachinesListResult, ServerFault>;
    /// The token runtimes that dial in present.
    async fn runtime_token(
        &self,
        _params: cookie_agent_protocol::MachinesRuntimeTokenParams,
    ) -> Result<cookie_agent_protocol::MachinesRuntimeTokenResult, ServerFault> {
        Err(ServerFault::method_not_found(
            cookie_agent_protocol::MACHINES_RUNTIME_TOKEN_METHOD,
        ))
    }
    /// Lists memory files.
    async fn list_memory(
        &self,
        params: cookie_agent_protocol::MemoryListParams,
    ) -> Result<cookie_agent_protocol::MemoryListResult, ServerFault>;
    /// Reads one memory whole.
    async fn read_memory(
        &self,
        params: cookie_agent_protocol::MemoryReadParams,
    ) -> Result<cookie_agent_protocol::MemoryReadResult, ServerFault>;
    /// Creates or replaces one memory from its whole text.
    async fn write_memory(
        &self,
        params: cookie_agent_protocol::MemoryWriteParams,
    ) -> Result<cookie_agent_protocol::MemoryWriteResult, ServerFault>;
    /// Deletes one memory.
    async fn delete_memory(
        &self,
        params: cookie_agent_protocol::MemoryDeleteParams,
    ) -> Result<cookie_agent_protocol::MemoryDeleteResult, ServerFault>;
    /// Lists the projects.
    async fn list_projects(
        &self,
        params: cookie_agent_protocol::ProjectsListParams,
    ) -> Result<cookie_agent_protocol::ProjectsListResult, ServerFault>;
    /// Reads one project with its `AGENTS.md`.
    async fn get_project(
        &self,
        params: cookie_agent_protocol::ProjectGetParams,
    ) -> Result<cookie_agent_protocol::ProjectGetResult, ServerFault>;
    /// Creates a project.
    async fn create_project(
        &self,
        params: cookie_agent_protocol::ProjectCreateParams,
    ) -> Result<cookie_agent_protocol::ProjectResult, ServerFault>;
    /// Changes a project at the revision last read.
    async fn update_project(
        &self,
        params: cookie_agent_protocol::ProjectUpdateParams,
    ) -> Result<cookie_agent_protocol::ProjectResult, ServerFault>;
    /// Deletes a project with its sessions and memories.
    async fn delete_project(
        &self,
        params: cookie_agent_protocol::ProjectDeleteParams,
    ) -> Result<cookie_agent_protocol::ProjectDeleteResult, ServerFault>;
    /// Moves a root session into a project or out of one.
    async fn set_session_project(
        &self,
        params: cookie_agent_protocol::SessionProjectSetParams,
    ) -> Result<cookie_agent_protocol::SessionProjectSetResult, ServerFault>;
    /// Sets one of the config options of a session's ACP agent.
    async fn set_session_agent_option(
        &self,
        params: cookie_agent_protocol::SessionAgentOptionSetParams,
    ) -> Result<cookie_agent_protocol::SessionAgentOptionSetResult, ServerFault>;
    /// Lists the cron jobs with their state and history.
    async fn list_crons(
        &self,
        params: cookie_agent_protocol::CronsListParams,
    ) -> Result<cookie_agent_protocol::CronsListResult, ServerFault>;
    /// Creates a cron job.
    async fn create_cron(
        &self,
        params: cookie_agent_protocol::CronCreateParams,
    ) -> Result<cookie_agent_protocol::CronJobResult, ServerFault>;
    /// Changes a cron job.
    async fn update_cron(
        &self,
        params: cookie_agent_protocol::CronUpdateParams,
    ) -> Result<cookie_agent_protocol::CronJobResult, ServerFault>;
    /// Deletes a cron job.
    async fn delete_cron(
        &self,
        params: cookie_agent_protocol::CronDeleteParams,
    ) -> Result<cookie_agent_protocol::CronDeleteResult, ServerFault>;
    /// Fires a cron job now.
    async fn run_cron(
        &self,
        params: cookie_agent_protocol::CronRunParams,
    ) -> Result<cookie_agent_protocol::CronRunResult, ServerFault>;
    /// Lists the webhooks with their state and history.
    async fn list_webhooks(
        &self,
        params: cookie_agent_protocol::WebhooksListParams,
    ) -> Result<cookie_agent_protocol::WebhooksListResult, ServerFault>;
    /// Lists the forwards, every one or a session tree's.
    async fn list_forwards(
        &self,
        params: cookie_agent_protocol::ForwardsListParams,
    ) -> Result<cookie_agent_protocol::ForwardsListResult, ServerFault>;
    /// Makes the user's forward.
    async fn create_forward(
        &self,
        params: cookie_agent_protocol::ForwardCreateParams,
    ) -> Result<cookie_agent_protocol::ForwardResult, ServerFault>;
    /// Changes a forward's title or expiry.
    async fn update_forward(
        &self,
        params: cookie_agent_protocol::ForwardUpdateParams,
    ) -> Result<cookie_agent_protocol::ForwardResult, ServerFault>;
    /// Stops and deletes a forward.
    async fn delete_forward(
        &self,
        params: cookie_agent_protocol::ForwardDeleteParams,
    ) -> Result<cookie_agent_protocol::ForwardDeleteResult, ServerFault>;
    /// Creates a webhook.
    async fn create_webhook(
        &self,
        params: cookie_agent_protocol::WebhookCreateParams,
    ) -> Result<cookie_agent_protocol::WebhookResult, ServerFault>;
    /// Changes a webhook.
    async fn update_webhook(
        &self,
        params: cookie_agent_protocol::WebhookUpdateParams,
    ) -> Result<cookie_agent_protocol::WebhookResult, ServerFault>;
    /// Deletes a webhook.
    async fn delete_webhook(
        &self,
        params: cookie_agent_protocol::WebhookDeleteParams,
    ) -> Result<cookie_agent_protocol::WebhookDeleteResult, ServerFault>;
    /// Gives a webhook a new URL token or signing secret.
    async fn rotate_webhook(
        &self,
        params: cookie_agent_protocol::WebhookRotateParams,
    ) -> Result<cookie_agent_protocol::WebhookResult, ServerFault>;
    /// A webhook's signing secret.
    async fn webhook_secret(
        &self,
        params: cookie_agent_protocol::WebhookSecretParams,
    ) -> Result<cookie_agent_protocol::WebhookSecretResult, ServerFault>;
    /// One event of a webhook's history with its request.
    async fn webhook_event(
        &self,
        params: cookie_agent_protocol::WebhookEventParams,
    ) -> Result<cookie_agent_protocol::WebhookEventResult, ServerFault>;
    /// Delivers a test event.
    async fn test_webhook(
        &self,
        params: cookie_agent_protocol::WebhookTestParams,
    ) -> Result<cookie_agent_protocol::WebhookTestResult, ServerFault>;
    /// The daemon's push key and the browsers it pushes to.
    async fn get_notifications(
        &self,
        params: cookie_agent_protocol::NotificationsGetParams,
    ) -> Result<cookie_agent_protocol::NotificationsGetResult, ServerFault>;
    /// Registers a browser's push subscription.
    async fn subscribe_notifications(
        &self,
        params: cookie_agent_protocol::NotificationsSubscribeParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::NotificationsSubscribeResult, ServerFault>;
    /// Removes a push subscription.
    async fn unsubscribe_notifications(
        &self,
        params: cookie_agent_protocol::NotificationsUnsubscribeParams,
    ) -> Result<cookie_agent_protocol::NotificationsUnsubscribeResult, ServerFault>;
    /// Sends a test push to one subscription.
    async fn test_notifications(
        &self,
        params: cookie_agent_protocol::NotificationsTestParams,
    ) -> Result<cookie_agent_protocol::NotificationsTestResult, ServerFault>;
    /// Records what this connection shows the user now.
    async fn set_client_presence(
        &self,
        params: cookie_agent_protocol::ClientPresenceParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::ClientPresenceResult, ServerFault>;
    /// Marks root sessions unread or read.
    async fn set_session_unread(
        &self,
        params: cookie_agent_protocol::SessionUnreadSetParams,
    ) -> Result<cookie_agent_protocol::SessionUnreadSetResult, ServerFault>;
    /// Pins or unpins root sessions.
    async fn set_session_pinned(
        &self,
        params: cookie_agent_protocol::SessionPinSetParams,
    ) -> Result<cookie_agent_protocol::SessionPinSetResult, ServerFault>;
    /// Lists the configured plugins.
    async fn list_plugins(
        &self,
        params: cookie_agent_protocol::PluginsListParams,
    ) -> Result<cookie_agent_protocol::PluginsListResult, ServerFault>;
    /// Starts a plugin again now.
    async fn restart_plugin(
        &self,
        params: cookie_agent_protocol::PluginsRestartParams,
    ) -> Result<cookie_agent_protocol::PluginsRestartResult, ServerFault>;
    /// A plugin's settings form and the values a client may see.
    async fn get_plugin_settings(
        &self,
        params: cookie_agent_protocol::PluginsSettingsGetParams,
    ) -> Result<cookie_agent_protocol::PluginsSettingsGetResult, ServerFault>;
    /// Changes a plugin's settings.
    async fn set_plugin_settings(
        &self,
        params: cookie_agent_protocol::PluginsSettingsSetParams,
    ) -> Result<cookie_agent_protocol::PluginsSettingsSetResult, ServerFault>;
    /// The configuration documents on disk.
    async fn get_config(
        &self,
        params: cookie_agent_protocol::ConfigGetParams,
    ) -> Result<cookie_agent_protocol::ConfigGetResult, ServerFault>;
    /// Changes the configuration.
    async fn apply_config(
        &self,
        params: cookie_agent_protocol::ConfigApplyParams,
    ) -> Result<cookie_agent_protocol::ConfigApplyResult, ServerFault>;
    /// Re-reads and applies the configuration.
    async fn reload_config(
        &self,
        params: cookie_agent_protocol::ConfigReloadParams,
    ) -> Result<cookie_agent_protocol::ConfigReloadResult, ServerFault>;
    /// Schedules a restart of the daemon. A daemon that cannot relaunch
    /// itself, such as one embedded in another program, refuses with
    /// `restart_unsupported`, which is what this default does.
    async fn restart_daemon(
        &self,
        _params: cookie_agent_protocol::DaemonRestartParams,
        _context: &ServerContext,
    ) -> Result<cookie_agent_protocol::DaemonRestartResult, ServerFault> {
        Err(ServerFault::from_error(
            cookie_agent_protocol::errors::RESTART_UNSUPPORTED
                .error()
                .build(),
        ))
    }
    /// Whether the daemon is set up.
    async fn get_onboarding(
        &self,
        params: cookie_agent_protocol::OnboardingGetParams,
    ) -> Result<cookie_agent_protocol::OnboardingStatus, ServerFault>;
    /// What installing the starter kit would do.
    async fn preview_onboarding(
        &self,
        params: cookie_agent_protocol::OnboardingPreviewParams,
    ) -> Result<cookie_agent_protocol::OnboardingPreviewResult, ServerFault>;
    /// Sets the models and installs the starter kit.
    async fn run_onboarding(
        &self,
        params: cookie_agent_protocol::OnboardingRunParams,
    ) -> Result<cookie_agent_protocol::OnboardingRunResult, ServerFault>;
    /// Starts a declared ACP agent and opens a session to see it works.
    async fn check_acp_agent(
        &self,
        params: cookie_agent_protocol::AcpCheckParams,
    ) -> Result<cookie_agent_protocol::AcpCheckResult, ServerFault>;
    /// Moves an executing call to the background.
    async fn background_tool(
        &self,
        params: cookie_agent_protocol::RunToolBackgroundParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::RunToolBackgroundResult, ServerFault>;
    async fn list_background(
        &self,
        params: cookie_agent_protocol::SessionBackgroundListParams,
    ) -> Result<cookie_agent_protocol::SessionBackgroundListResult, ServerFault>;
    /// Stops a background call as the user.
    async fn stop_background(
        &self,
        params: cookie_agent_protocol::SessionBackgroundStopParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SessionBackgroundStopResult, ServerFault>;
    /// Stops following an ACP agent's own background command as the user.
    async fn forget_background(
        &self,
        params: cookie_agent_protocol::SessionBackgroundForgetParams,
    ) -> Result<cookie_agent_protocol::SessionBackgroundForgetResult, ServerFault>;
    async fn list_mcp_servers(
        &self,
        params: McpServerListParams,
    ) -> Result<McpServerListResult, ServerFault>;
    async fn add_mcp_server(
        &self,
        params: McpServerAddParams,
    ) -> Result<McpServerMutationResult, ServerFault>;
    async fn edit_mcp_server(
        &self,
        params: McpServerEditParams,
    ) -> Result<McpServerMutationResult, ServerFault>;
    async fn remove_mcp_server(
        &self,
        params: McpServerNameParams,
    ) -> Result<McpServerMutationResult, ServerFault>;
    async fn set_mcp_server_enabled(
        &self,
        params: McpServerSetEnabledParams,
    ) -> Result<McpServerMutationResult, ServerFault>;
    /// Renames a server (client protocol 1.37.0).
    async fn rename_mcp_server(
        &self,
        _params: cookie_agent_protocol::McpServerRenameParams,
    ) -> Result<McpServerMutationResult, ServerFault> {
        Err(ServerFault::from_error(
            cookie_agent_protocol::errors::UNKNOWN_METHOD
                .error()
                .build(),
        ))
    }
    async fn reconnect_mcp_server(
        &self,
        params: McpServerReconnectParams,
    ) -> Result<McpServerMutationResult, ServerFault>;
    async fn persist_mcp_server(
        &self,
        params: McpServerPersistParams,
    ) -> Result<McpServerMutationResult, ServerFault>;
    /// Starts an upload into the store of a session's tree. It belongs to
    /// this connection, which may have a bounded number in progress, and is
    /// dropped when the connection closes.
    async fn begin_upload(
        &self,
        params: cookie_agent_protocol::ArtifactUploadBeginParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::ArtifactUploadBeginResult, ServerFault>;
    /// Appends the next chunk of one of this connection's uploads.
    async fn upload_chunk(
        &self,
        params: cookie_agent_protocol::ArtifactUploadChunkParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::ArtifactUploadChunkResult, ServerFault>;
    /// Checks, validates, and stores one of this connection's uploads.
    async fn finish_upload(
        &self,
        params: cookie_agent_protocol::ArtifactUploadFinishParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::ArtifactUploadFinishResult, ServerFault>;
    /// Drops one of this connection's uploads.
    async fn cancel_upload(
        &self,
        params: cookie_agent_protocol::ArtifactUploadCancelParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::ArtifactUploadCancelResult, ServerFault>;
    /// Begins a voice recording on this connection, to transcribe once it
    /// arrives (`docs/site/specs/voice-input.md` section 7.2).
    async fn begin_transcription(
        &self,
        _params: cookie_agent_protocol::SpeechTranscribeBeginParams,
        _context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SpeechTranscribeBeginResult, ServerFault> {
        Err(ServerFault::method_not_found(
            cookie_agent_protocol::SPEECH_TRANSCRIBE_BEGIN_METHOD,
        ))
    }
    /// Appends the next chunk of one of this connection's recordings.
    async fn transcription_chunk(
        &self,
        _params: cookie_agent_protocol::SpeechTranscribeChunkParams,
        _context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SpeechTranscribeChunkResult, ServerFault> {
        Err(ServerFault::method_not_found(
            cookie_agent_protocol::SPEECH_TRANSCRIBE_CHUNK_METHOD,
        ))
    }
    /// Checks and transcribes one of this connection's recordings.
    async fn finish_transcription(
        &self,
        _params: cookie_agent_protocol::SpeechTranscribeFinishParams,
        _context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SpeechTranscribeFinishResult, ServerFault> {
        Err(ServerFault::method_not_found(
            cookie_agent_protocol::SPEECH_TRANSCRIBE_FINISH_METHOD,
        ))
    }
    /// Drops one of this connection's recordings, or abandons its
    /// transcription.
    async fn cancel_transcription(
        &self,
        _params: cookie_agent_protocol::SpeechTranscribeCancelParams,
        _context: &ServerContext,
    ) -> Result<cookie_agent_protocol::SpeechTranscribeCancelResult, ServerFault> {
        Err(ServerFault::method_not_found(
            cookie_agent_protocol::SPEECH_TRANSCRIBE_CANCEL_METHOD,
        ))
    }
    /// A store's assets, newest first.
    async fn list_assets(
        &self,
        params: cookie_agent_protocol::AssetsListParams,
    ) -> Result<cookie_agent_protocol::AssetsListResult, ServerFault>;

    async fn search_assets(
        &self,
        params: cookie_agent_protocol::AssetsSearchParams,
    ) -> Result<cookie_agent_protocol::AssetsSearchResult, ServerFault>;

    async fn decide_attachment(
        &self,
        params: cookie_agent_protocol::AttachmentDecideParams,
    ) -> Result<cookie_agent_protocol::AttachmentDecideResult, ServerFault>;

    async fn save_attachment_asset(
        &self,
        params: cookie_agent_protocol::AttachmentSaveAssetParams,
    ) -> Result<cookie_agent_protocol::AttachmentSaveAssetResult, ServerFault>;
    /// One asset as it is now.
    async fn get_asset(
        &self,
        params: cookie_agent_protocol::AssetGetParams,
    ) -> Result<cookie_agent_protocol::AssetGetResult, ServerFault>;
    /// Reads a range of an asset's current content.
    async fn read_asset(
        &self,
        params: cookie_agent_protocol::AssetReadParams,
    ) -> Result<cookie_agent_protocol::AssetReadResult, ServerFault>;
    /// The files of a folder asset's current content.
    async fn asset_manifest(
        &self,
        params: cookie_agent_protocol::AssetManifestParams,
    ) -> Result<cookie_agent_protocol::FolderManifestResult, ServerFault>;
    /// A small picture of an asset's current content.
    async fn asset_thumbnail(
        &self,
        params: cookie_agent_protocol::AssetThumbnailParams,
    ) -> Result<cookie_agent_protocol::AssetThumbnailResult, ServerFault>;
    /// Gives an asset a new title.
    async fn rename_asset(
        &self,
        params: cookie_agent_protocol::AssetRenameParams,
    ) -> Result<cookie_agent_protocol::AssetRenameResult, ServerFault>;
    /// Deletes an asset.
    async fn delete_asset(
        &self,
        params: cookie_agent_protocol::AssetDeleteParams,
    ) -> Result<cookie_agent_protocol::AssetDeleteResult, ServerFault>;
    /// Whether the star card shows.
    async fn star_status(
        &self,
        params: cookie_agent_protocol::StarStatusParams,
    ) -> Result<cookie_agent_protocol::StarStatusResult, ServerFault>;
    /// Records what the user did with the star card.
    async fn star_answer(
        &self,
        params: cookie_agent_protocol::StarAnswerParams,
    ) -> Result<cookie_agent_protocol::StarAnswerResult, ServerFault>;
    /// Lists the share links.
    async fn list_shares(
        &self,
        params: cookie_agent_protocol::SharesListParams,
    ) -> Result<cookie_agent_protocol::SharesListResult, ServerFault>;
    /// Makes a share link, or returns one the asset has.
    async fn create_share(
        &self,
        params: cookie_agent_protocol::ShareCreateParams,
    ) -> Result<cookie_agent_protocol::ShareCreateResult, ServerFault>;
    /// Changes a share link's title or expiry.
    async fn update_share(
        &self,
        params: cookie_agent_protocol::ShareUpdateParams,
    ) -> Result<cookie_agent_protocol::ShareUpdateResult, ServerFault>;
    /// Makes a conversation share.
    async fn create_session_share(
        &self,
        params: cookie_agent_protocol::SessionShareCreateParams,
    ) -> Result<cookie_agent_protocol::SessionShareResult, ServerFault>;
    /// Makes a link to a web forward.
    async fn create_forward_share(
        &self,
        params: cookie_agent_protocol::ForwardShareCreateParams,
    ) -> Result<cookie_agent_protocol::ForwardShareResult, ServerFault>;
    /// Changes a conversation share.
    async fn update_session_share(
        &self,
        params: cookie_agent_protocol::SessionShareUpdateParams,
    ) -> Result<cookie_agent_protocol::SessionShareResult, ServerFault>;
    /// Revokes a share link.
    async fn revoke_share(
        &self,
        params: cookie_agent_protocol::ShareRevokeParams,
    ) -> Result<cookie_agent_protocol::ShareRevokeResult, ServerFault>;
    /// Revokes every share link.
    async fn revoke_all_shares(
        &self,
        params: cookie_agent_protocol::SharesRevokeAllParams,
    ) -> Result<cookie_agent_protocol::SharesRevokeAllResult, ServerFault>;
    /// Reads a range of any artifact in the store of a session's tree.
    async fn read_artifact(
        &self,
        params: cookie_agent_protocol::ArtifactReadParams,
    ) -> Result<cookie_agent_protocol::ArtifactReadResult, ServerFault>;
    /// One folder's entries on a machine (`files.list`).
    async fn files_list(
        &self,
        params: cookie_agent_protocol::FilesListParams,
    ) -> Result<cookie_agent_protocol::FilesListResult, ServerFault>;
    /// Bytes of a file on a machine (`files.read`).
    async fn files_read(
        &self,
        params: cookie_agent_protocol::FilesReadParams,
    ) -> Result<cookie_agent_protocol::FilesReadResult, ServerFault>;
    /// Where files of a machine are served over HTTP (`files.urls`).
    async fn files_urls(
        &self,
        params: cookie_agent_protocol::FilesUrlsParams,
    ) -> Result<cookie_agent_protocol::FilesUrlsResult, ServerFault>;
    /// Makes a folder on a machine (`files.mkdir`).
    async fn files_mkdir(
        &self,
        params: cookie_agent_protocol::FilesMkdirParams,
    ) -> Result<cookie_agent_protocol::FilesMkdirResult, ServerFault>;
    /// Saves a file of a machine as an asset (`files.save_asset`).
    async fn files_save_asset(
        &self,
        params: cookie_agent_protocol::FilesSaveAssetParams,
    ) -> Result<cookie_agent_protocol::FilesSaveAssetResult, ServerFault>;
    /// Writes a whole file on a machine (`files.write`, client protocol 1.114.0).
    async fn files_write(
        &self,
        params: cookie_agent_protocol::FilesWriteParams,
    ) -> Result<cookie_agent_protocol::FilesWriteResult, ServerFault>;
    /// Renames a file or folder on a machine (`files.rename`).
    async fn files_rename(
        &self,
        params: cookie_agent_protocol::FilesRenameParams,
    ) -> Result<cookie_agent_protocol::FilesRenameResult, ServerFault>;
    /// Removes files and folders on a machine permanently (`files.remove`).
    async fn files_remove(
        &self,
        params: cookie_agent_protocol::FilesRemoveParams,
    ) -> Result<cookie_agent_protocol::FilesRemoveResult, ServerFault>;
    /// Copies files and folders into a folder, maybe on another machine (`files.copy`, client protocol 1.115.0).
    async fn files_copy(
        &self,
        params: cookie_agent_protocol::FilesCopyParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::FilesOpResult, ServerFault>;
    /// Moves files and folders into a folder (`files.move`).
    async fn files_move(
        &self,
        params: cookie_agent_protocol::FilesCopyParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::FilesOpResult, ServerFault>;
    /// Starts an upload of files into a folder (`files.upload.begin`).
    async fn files_upload_begin(
        &self,
        params: cookie_agent_protocol::FilesUploadBeginParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::FilesUploadBeginResult, ServerFault>;
    /// An uploaded item's next bytes (`files.upload.chunk`).
    async fn files_upload_chunk(
        &self,
        params: cookie_agent_protocol::FilesUploadChunkParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::FilesAck, ServerFault>;
    /// Puts an uploaded item in place (`files.upload.finish`).
    async fn files_upload_finish(
        &self,
        params: cookie_agent_protocol::FilesUploadFinishParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::FilesUploadItemResult, ServerFault>;
    /// Answers the conflict an operation waits on (`files.op.resolve`).
    async fn files_op_resolve(
        &self,
        params: cookie_agent_protocol::FilesOpResolveParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::FilesAck, ServerFault>;
    /// Stops an operation (`files.op.cancel`).
    async fn files_op_cancel(
        &self,
        params: cookie_agent_protocol::FilesOpRef,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::FilesAck, ServerFault>;
    /// The operations running and those that ended lately (`files.ops`).
    async fn files_ops(
        &self,
        params: cookie_agent_protocol::FilesOpsParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::FilesOpsResult, ServerFault>;
    /// Where artifacts and assets are served over HTTP.
    async fn content_urls(
        &self,
        params: cookie_agent_protocol::ContentUrlsParams,
        context: &ServerContext,
    ) -> Result<cookie_agent_protocol::ContentUrlsResult, ServerFault>;
    /// The files of a folder artifact in the store of a session's tree.
    async fn artifact_manifest(
        &self,
        params: cookie_agent_protocol::ArtifactManifestParams,
    ) -> Result<cookie_agent_protocol::FolderManifestResult, ServerFault>;
    /// A small picture of an artifact of a session's tree.
    async fn artifact_thumbnail(
        &self,
        params: cookie_agent_protocol::ArtifactThumbnailParams,
    ) -> Result<cookie_agent_protocol::AssetThumbnailResult, ServerFault>;
    /// What a message would give its model of each of a draft's files.
    async fn attachment_delivery(
        &self,
        params: cookie_agent_protocol::AttachmentDeliveryParams,
    ) -> Result<cookie_agent_protocol::AttachmentDeliveryResult, ServerFault>;
    async fn runtime_snapshot(
        &self,
        params: RuntimeSnapshotGetParams,
    ) -> Result<RuntimeSnapshotResult, ServerFault>;
    async fn connect_provider(
        &self,
        params: ProviderConnectParams,
    ) -> Result<ProviderConnectResult, ServerFault>;
    async fn disconnect_provider(
        &self,
        params: ProviderDisconnectParams,
    ) -> Result<ProviderDisconnectResult, ServerFault>;
    /// Starts a provider's interactive sign-in.
    async fn begin_provider_auth(
        &self,
        _params: cookie_agent_protocol::ProviderAuthBeginParams,
    ) -> Result<cookie_agent_protocol::ProviderAuthBeginResult, ServerFault> {
        Err(ServerFault::method_not_found(
            cookie_agent_protocol::PROVIDER_AUTH_BEGIN_METHOD,
        ))
    }
    /// Finishes a provider's sign-in with the browser's landing address.
    async fn complete_provider_auth(
        &self,
        _params: cookie_agent_protocol::ProviderAuthCompleteParams,
    ) -> Result<cookie_agent_protocol::ProviderAuthCompleteResult, ServerFault> {
        Err(ServerFault::method_not_found(
            cookie_agent_protocol::PROVIDER_AUTH_COMPLETE_METHOD,
        ))
    }
    /// Drops a provider's sign-in in progress.
    async fn cancel_provider_auth(
        &self,
        _params: cookie_agent_protocol::ProviderAuthCancelParams,
    ) -> Result<cookie_agent_protocol::ProviderAuthCancelResult, ServerFault> {
        Err(ServerFault::method_not_found(
            cookie_agent_protocol::PROVIDER_AUTH_CANCEL_METHOD,
        ))
    }
}

/// JSON-RPC failure returned by a [`ServerProtocol`] implementation.
#[derive(Debug)]
pub struct ServerFault {
    pub code: i32,
    pub message: std::borrow::Cow<'static, str>,
    pub data: Option<Value>,
}

impl ServerFault {
    #[must_use]
    pub const fn new(code: i32, message: &'static str, data: Option<Value>) -> Self {
        Self {
            code,
            message: std::borrow::Cow::Borrowed(message),
            data,
        }
    }

    /// The fault that answers with `error`, such as one built from the
    /// error registry ([`cookie_agent_protocol::errors`]).
    #[must_use]
    pub fn from_error(error: JsonRpcError) -> Self {
        Self {
            code: error.code,
            message: std::borrow::Cow::Owned(error.message),
            data: error.data,
        }
    }

    /// `method_not_found`, naming `method`.
    #[must_use]
    pub fn method_not_found(method: &str) -> Self {
        Self::from_error(
            cookie_agent_protocol::errors::UNKNOWN_METHOD
                .error()
                .field("method", method)
                .build(),
        )
    }

    /// `invalid_params`, with what was wrong as its detail.
    #[must_use]
    pub fn invalid_params(detail: impl Into<String>) -> Self {
        Self::from_error(
            cookie_agent_protocol::errors::BAD_PARAMS
                .error()
                .detail(detail)
                .build(),
        )
    }

    #[must_use]
    pub fn internal() -> Self {
        Self::from_error(cookie_agent_protocol::errors::INTERNAL.error().build())
    }

    /// An error of the registry's `code` with no fields, and `detail`.
    #[must_use]
    pub fn registry(
        code: &'static cookie_agent_protocol::errors::ErrorCode,
        detail: impl Into<String>,
    ) -> Self {
        Self::from_error(code.error().detail(detail).build())
    }
}

struct ConnectionShutdown(CancellationToken);

impl Drop for ConnectionShutdown {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// How a connection proves it may use the daemon.
#[derive(Clone)]
pub enum Authentication {
    /// The transport already proved it: an in-process connection, or a
    /// WebSocket upgrade that presented the token in `Authorization`.
    Authenticated,
    /// The connection must send this token in its `handshake`. Until it
    /// does, only `handshake` is answered, and a connection that has not
    /// authenticated within [`AUTHENTICATION_DEADLINE`] is closed.
    Token(Arc<zeroize::Zeroizing<String>>),
}

impl std::fmt::Debug for Authentication {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Authenticated => formatter.write_str("Authenticated"),
            Self::Token(_) => formatter.write_str("Token(<redacted>)"),
        }
    }
}

/// How long a connection that must authenticate in its handshake may take.
pub const AUTHENTICATION_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// Run one complete server-side protocol session over a transport.
///
/// The connection first authenticates and completes its handshake: before
/// it has authenticated only `handshake` is answered (anything else gets
/// `unauthenticated`), a wrong token is answered with `unauthenticated` and
/// closes the connection, and so does the [`AUTHENTICATION_DEADLINE`]
/// passing. After the handshake, requests run concurrently and each
/// response is written as soon as it is ready; clients match responses by
/// id. A slow request, such as a large replay, never holds up the ones
/// behind it.
pub async fn serve<T, S>(
    server: Arc<S>,
    transport: T,
    shutdown: CancellationToken,
    authentication: Authentication,
) -> Result<(), TransportError>
where
    T: Transport,
    S: ServerProtocol,
{
    let status = server.status();
    let about = server.about();
    serve_within(
        Gate {
            server: Some(server),
            pending: None,
            status,
            about,
            guard: None,
        },
        transport,
        shutdown,
        authentication,
        AUTHENTICATION_DEADLINE,
    )
    .await
}

/// A daemon that may still be starting, as a connection serves it: the
/// server it hands over to once ready, and its status meanwhile
/// (`docs/site/specs/daemon-startup.md`).
pub struct Startup<S> {
    /// Set once the daemon is ready to serve.
    pub server: Arc<std::sync::OnceLock<Arc<S>>>,
    pub status: watch::Receiver<DaemonStatus>,
    /// What the handshake says about the daemon.
    pub about: About,
    /// What limits the connection, when it is not the owner's.
    pub guard: Option<Arc<dyn ConnectionGuard>>,
}

/// What a handshake says about the daemon.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct About {
    /// The daemon's own version.
    pub engine_version: String,
    /// Where its web page can be reached, when that is configured.
    pub page_url: Option<String>,
    /// What the web page stores to open plugin pages, when the daemon
    /// serves them on this connection's listener.
    pub page_ticket: Option<String>,
    /// The base of its share links, when that is configured.
    pub share_url: Option<String>,
    /// The mode a new session tree starts in, when the daemon says.
    pub default_permission_mode: Option<cookie_agent_protocol::PermissionMode>,
}

/// [`serve`] for a daemon that may still be starting. Until its server is
/// set, the connection answers `handshake` (with the status, for a client
/// that reads it), `daemon.status`, and refuses anything else with
/// `daemon_starting`; an older client's handshake waits for the server.
/// Once the status changes with the server set, the same connection is
/// served as [`serve`] serves one. A daemon whose startup fails tells the
/// connection and closes it.
pub async fn serve_starting<T, S>(
    startup: Startup<S>,
    transport: T,
    shutdown: CancellationToken,
    authentication: Authentication,
) -> Result<(), TransportError>
where
    T: Transport,
    S: ServerProtocol,
{
    let server = startup.server.get().cloned();
    serve_within(
        Gate {
            pending: server.is_none().then_some(startup.server),
            server,
            status: Some(startup.status),
            about: startup.about,
            guard: startup.guard,
        },
        transport,
        shutdown,
        authentication,
        AUTHENTICATION_DEADLINE,
    )
    .await
}

/// What one connection serves.
struct Gate<S> {
    /// The server, once the daemon has one.
    server: Option<Arc<S>>,
    /// Where the server appears while the daemon starts.
    pending: Option<Arc<std::sync::OnceLock<Arc<S>>>>,
    status: Option<watch::Receiver<DaemonStatus>>,
    about: About,
    guard: Option<Arc<dyn ConnectionGuard>>,
}

/// How often a connection is sent the daemon's status at most; a phase
/// change goes at once.
const STATUS_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);

/// The next change of `status`, or never without one. A status whose
/// sender went away stops being watched.
async fn status_changed(status: &mut Option<watch::Receiver<DaemonStatus>>) {
    let Some(receiver) = status else {
        return std::future::pending().await;
    };
    if receiver.changed().await.is_err() {
        *status = None;
        std::future::pending::<()>().await;
    }
}

fn status_notification(status: &DaemonStatus) -> Result<String, TransportError> {
    Ok(NotificationRef::new(cookie_agent_protocol::DAEMON_STATUS_METHOD, status).to_text()?)
}

/// `daemon_starting`, carrying `status`.
fn daemon_starting(status: &DaemonStatus) -> ServerFault {
    ServerFault::from_error(
        cookie_agent_protocol::errors::DAEMON_STARTING
            .error()
            .field("status", status)
            .build(),
    )
}

/// The error a failed status carries, or `daemon_start_failed` without one.
fn start_failed(status: &DaemonStatus) -> ServerFault {
    ServerFault::from_error(status.error.clone().unwrap_or_else(|| {
        cookie_agent_protocol::errors::DAEMON_START_FAILED
            .error()
            .build()
    }))
}

#[allow(clippy::too_many_lines)]
async fn serve_within<T, S>(
    gate: Gate<S>,
    mut transport: T,
    shutdown: CancellationToken,
    authentication: Authentication,
    deadline: std::time::Duration,
) -> Result<(), TransportError>
where
    T: Transport,
    S: ServerProtocol,
{
    let Gate {
        mut server,
        pending,
        mut status,
        about,
        guard,
    } = gate;
    let (outbound, mut outbound_rx) = mpsc::channel(OUTBOUND_QUEUE_CAPACITY);
    let context = ServerContext::new(outbound, shutdown, guard.clone());
    let _guard = ConnectionShutdown(context.shutdown());
    let in_flight = Arc::new(Semaphore::new(MAX_IN_FLIGHT_REQUESTS));
    let mut permit = None;
    let mut handshaken = false;
    // An older client's handshake, answered once the daemon is ready.
    let mut held: Option<(JsonRpcId, ClientHello)> = None;
    // The client reads `daemon.status`.
    let mut reads_status = false;
    // The phase last sent, when the status may go next, and whether a
    // change waits for that.
    let mut sent_phase: Option<DaemonPhase> = None;
    let mut status_next = tokio::time::Instant::now();
    let mut status_waiting = false;
    let mut authentication = authentication;
    let unauthenticated_until = tokio::time::sleep(deadline);
    tokio::pin!(unauthenticated_until);
    if let Some(status) = &mut status {
        status.mark_unchanged();
    }
    loop {
        let authenticated = matches!(authentication, Authentication::Authenticated);
        tokio::select! {
            () = context.shutdown.cancelled() => {
                finish_and_close(&mut transport, &mut outbound_rx, guard.as_deref()).await;
                return Ok(());
            }
            () = &mut unauthenticated_until, if !authenticated => return Ok(()),
            () = status_changed(&mut status) => {
                let Some(current) = status.as_mut().map(|status| status.borrow_and_update().clone()) else {
                    continue;
                };
                if server.is_none()
                    && let Some(ready) = pending.as_ref().and_then(|pending| pending.get().cloned())
                {
                    server = Some(Arc::clone(&ready));
                    if let Some((id, hello)) = held.take() {
                        handshaken = true;
                        let hello = server_hello(&context, &hello, &ready.about(), None);
                        transport.send(MessageFrame::Text(success_response(&id, &hello)?)).await?;
                    }
                    if handshaken {
                        ready.connected(context.clone()).await;
                    }
                }
                if current.phase == DaemonPhase::Failed && server.is_none() {
                    if let Some((id, _)) = held.take() {
                        let response = error_response(Some(id), start_failed(&current))?;
                        transport.send(MessageFrame::Text(response)).await?;
                    } else if handshaken && reads_status {
                        transport.send(MessageFrame::Text(status_notification(&current)?)).await?;
                    }
                    finish_and_close(&mut transport, &mut outbound_rx, guard.as_deref()).await;
                    return Ok(());
                }
                if !(handshaken && reads_status) {
                    continue;
                }
                let now = tokio::time::Instant::now();
                if sent_phase != Some(current.phase) || now >= status_next {
                    transport.send(MessageFrame::Text(status_notification(&current)?)).await?;
                    sent_phase = Some(current.phase);
                    status_next = now + STATUS_INTERVAL;
                    status_waiting = false;
                } else {
                    status_waiting = true;
                }
            }
            () = tokio::time::sleep_until(status_next), if status_waiting => {
                status_waiting = false;
                let Some(current) = status.as_ref().map(|status| status.borrow().clone()) else {
                    continue;
                };
                transport.send(MessageFrame::Text(status_notification(&current)?)).await?;
                sent_phase = Some(current.phase);
                status_next = tokio::time::Instant::now() + STATUS_INTERVAL;
            }
            acquired = in_flight.clone().acquire_owned(), if permit.is_none() => {
                permit = Some(acquired.expect("the in-flight semaphore is never closed"));
            }
            incoming = transport.recv(), if permit.is_some() => {
                let Some(frame) = incoming? else { return Ok(()); };
                let incoming = match parse_incoming(frame).and_then(classify_incoming) {
                    Ok(incoming) => incoming,
                    Err(fault) => {
                        transport.send(MessageFrame::Text(error_response(None, fault)?)).await?;
                        continue;
                    }
                };
                if !handshaken {
                    // A connection the server is already shutting down (one
                    // accepted as a restart began) never completes its
                    // handshake: its client would take it for a connection
                    // that works, then lose what it sends at once.
                    if context.shutdown.is_cancelled() {
                        finish_and_close(&mut transport, &mut outbound_rx, guard.as_deref()).await;
                        return Ok(());
                    }
                    let Incoming::Request { id, method, params } = incoming else {
                        continue;
                    };
                    let current = status.as_ref().map(|status| status.borrow().clone());
                    let (response, close) = if method != "handshake" {
                        let fault = if held.is_some() {
                            daemon_starting(&current.clone().unwrap_or_default())
                        } else if authenticated {
                            handshake_required()
                        } else {
                            unauthenticated()
                        };
                        (Some(error_response(Some(id), fault)?), false)
                    } else {
                        match decode_handshake(params) {
                            Ok(hello) => match authenticate(&authentication, &hello) {
                                Ok(()) => {
                                    authentication = Authentication::Authenticated;
                                    reads_status = status.is_some()
                                        && cookie_agent_protocol::reads_daemon_status(
                                            hello.protocol_version,
                                        );
                                    if server.is_none() && !reads_status {
                                        // An older client cannot tell a
                                        // starting daemon: it is answered
                                        // once the daemon is ready.
                                        held = Some((id, hello));
                                        (None, false)
                                    } else {
                                        handshaken = true;
                                        if let Some(current) = &current {
                                            sent_phase = Some(current.phase);
                                        }
                                        let hello = server_hello(
                                            &context,
                                            &hello,
                                            &about,
                                            current,
                                        );
                                        (Some(success_response(&id, &hello)?), false)
                                    }
                                }
                                Err(fault) => (Some(error_response(Some(id), fault)?), true),
                            },
                            Err(fault) => (Some(error_response(Some(id), fault)?), false),
                        }
                    };
                    if let Some(response) = response {
                        transport.send(MessageFrame::Text(response)).await?;
                    }
                    if close {
                        return Ok(());
                    }
                    if handshaken && let Some(server) = &server {
                        server.connected(context.clone()).await;
                    }
                    continue;
                }
                let Some(server) = server.clone() else {
                    // The daemon is starting: only its status is answered.
                    let Incoming::Request { id, method, params } = incoming else {
                        continue;
                    };
                    let current = status
                        .as_ref()
                        .map(|status| status.borrow().clone())
                        .unwrap_or_default();
                    let response = match method.as_str() {
                        cookie_agent_protocol::DAEMON_STATUS_METHOD => {
                            success_response(&id, &raw(&current))?
                        }
                        "handshake" => match decode_handshake(params) {
                            Ok(hello) => success_response(
                                &id,
                                &server_hello(&context, &hello, &about, Some(current)),
                            )?,
                            Err(fault) => error_response(Some(id), fault)?,
                        },
                        _ => error_response(Some(id), daemon_starting(&current))?,
                    };
                    transport.send(MessageFrame::Text(response)).await?;
                    continue;
                };
                let permit = permit.take();
                let (request_context, response_sent) = context.for_request();
                let guard = guard.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    // Opens the notification gate on every exit, a panic included.
                    let _response_sent = response_sent.drop_guard();
                    let response = match admitted(guard.as_deref(), &incoming).await {
                        Admitted::Yes => handle(server.as_ref(), incoming, &request_context).await,
                        Admitted::No(response) => response,
                    };
                    let Some(response) = response else {
                        return;
                    };
                    tokio::select! {
                        () = request_context.shutdown.cancelled() => {}
                        _ = request_context.queue(response) => {}
                    }
                });
            }
            Some(frame) = outbound_rx.recv() => {
                if !frame_passes(guard.as_deref(), &frame) {
                    context.queued.give_back(&frame);
                    continue;
                }
                let queued = context.queued.clone();
                let cost = queued.cost(&frame);
                // A notification queued as the client went away: the closed
                // transport ends the connection as reading its end does, not
                // as a failure.
                let sent = transport.send(MessageFrame::Text(frame)).await;
                queued.room.add_permits(cost as usize);
                match sent {
                    Err(TransportError::Closed) => return Ok(()),
                    result => result?,
                }
            }
        }
    }
}

/// How long a connection the server shuts down gets to send what it has
/// queued and finish its closing handshake.
const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(1);

/// Sends the replies and notifications already queued, then closes the
/// transport in an orderly way, all within [`SHUTDOWN_GRACE`].
async fn finish_and_close<T: Transport>(
    transport: &mut T,
    outbound: &mut mpsc::Receiver<String>,
    guard: Option<&dyn ConnectionGuard>,
) {
    let _ = tokio::time::timeout(SHUTDOWN_GRACE, async {
        while let Ok(frame) = outbound.try_recv() {
            if !frame_passes(guard, &frame) {
                continue;
            }
            if transport.send(MessageFrame::Text(frame)).await.is_err() {
                return;
            }
        }
        transport.close().await;
    })
    .await;
}

/// Checks a handshake's token where the transport did not authenticate the
/// connection. A connection the transport authenticated may send one too;
/// it is not needed and not checked.
fn authenticate(authentication: &Authentication, hello: &ClientHello) -> Result<(), ServerFault> {
    match (authentication, &hello.token) {
        (Authentication::Authenticated, _) => Ok(()),
        (Authentication::Token(expected), Some(token))
            if token_matches(token.as_str(), expected) =>
        {
            Ok(())
        }
        (Authentication::Token(_), _) => Err(unauthenticated()),
    }
}

/// Compares in time that depends only on the lengths.
fn token_matches(token: &str, expected: &str) -> bool {
    token.len() == expected.len()
        && token
            .bytes()
            .zip(expected.bytes())
            .fold(0_u8, |difference, (left, right)| {
                difference | (left ^ right)
            })
            == 0
}

/// What a guarded connection's guard says of one message.
enum Admitted {
    Yes,
    /// It does not run: this answers it, when it wants an answer.
    No(Option<String>),
}

/// Asks the connection's guard about a post-handshake message. A notification
/// from the client never runs on a guarded connection.
async fn admitted(guard: Option<&dyn ConnectionGuard>, incoming: &Incoming) -> Admitted {
    let Some(guard) = guard else {
        return Admitted::Yes;
    };
    match incoming {
        Incoming::Notification { .. } => Admitted::No(None),
        Incoming::Request { id, method, params } => {
            match guard.admit(method, params.as_ref()).await {
                Ok(()) => Admitted::Yes,
                Err(fault) => Admitted::No(error_response(Some(id.clone()), fault).ok()),
            }
        }
    }
}

/// Runs one post-handshake message and builds its response, if it has one.
async fn handle<S: ServerProtocol>(
    server: &S,
    incoming: Incoming,
    context: &ServerContext,
) -> Option<String> {
    match incoming {
        Incoming::Request { id, method, params } => {
            let result = if method == "handshake" {
                decode_handshake(params).map(|hello| {
                    let status = server.status().map(|status| status.borrow().clone());
                    server_hello(context, &hello, &server.about(), status)
                })
            } else if method == cookie_agent_protocol::DAEMON_STATUS_METHOD {
                decode_default::<cookie_agent_protocol::DaemonStatusParams>(params).map(|_| {
                    raw(&server
                        .status()
                        .map(|status| status.borrow().clone())
                        .unwrap_or_else(DaemonStatus::ready))
                })
            } else {
                dispatch(server, &method, params, context, true).await
            };
            let response = match result {
                Ok(result) => success_response(&id, &result),
                Err(fault) => error_response(Some(id.clone()), fault),
            };
            Some(response.unwrap_or_else(|_| {
                error_response(Some(id), ServerFault::internal())
                    .expect("an error response without data serializes")
            }))
        }
        Incoming::Notification { method, params } => {
            if method == "handshake" {
                let _ = decode_handshake(params);
            } else {
                let _ = dispatch(server, &method, params, context, false).await;
            }
            None
        }
    }
}

fn server_hello(
    context: &ServerContext,
    hello: &ClientHello,
    about: &About,
    status: Option<DaemonStatus>,
) -> Box<RawValue> {
    raw(&context.hello(hello, about, status))
}

fn raw<T: Serialize>(value: &T) -> Box<RawValue> {
    serde_json::value::to_raw_value(value).expect("a protocol value serializes")
}

async fn dispatch<S: ServerProtocol>(
    server: &S,
    method: &str,
    params: Option<Value>,
    context: &ServerContext,
    has_request_id: bool,
) -> Result<Box<RawValue>, ServerFault> {
    match method {
        "session.create" => value(server.create_session(decode(params)?).await?),
        "session.list" => value(server.list_sessions(decode_default(params)?).await?),
        "session.get" => value(server.get_session(decode(params)?).await?),
        cookie_agent_protocol::SESSION_GOAL_GET_METHOD => {
            value(server.get_session_goal(decode(params)?).await?)
        }
        cookie_agent_protocol::SESSION_GOAL_SET_METHOD => {
            value(server.set_session_goal(decode(params)?, context).await?)
        }
        cookie_agent_protocol::SESSION_GOAL_LIFECYCLE_METHOD => value(
            server
                .change_session_goal_lifecycle(decode(params)?, context)
                .await?,
        ),
        cookie_agent_protocol::SESSION_PRODUCERS_METHOD => {
            value(server.session_producers(decode(params)?).await?)
        }
        "session.usage" => value(server.session_usage(decode(params)?).await?),
        "session.tree_usage" => value(server.session_tree_usage(decode(params)?).await?),
        "session.children" => value(server.session_children(decode(params)?).await?),
        "session.tree" => value(server.session_tree(decode(params)?).await?),
        "session.resume" => value(server.resume_session(decode(params)?).await?),
        "session.rename" => value(
            server
                .rename_session(decode_rename(params)?, context)
                .await?,
        ),
        "session.set_permission_mode" => {
            value(server.set_permission_mode(decode(params)?, context).await?)
        }
        "session.permission.get" => value(server.get_session_permissions(decode(params)?).await?),
        cookie_agent_protocol::SESSION_TOOLS_GET_METHOD => {
            value(server.get_session_tools(decode(params)?).await?)
        }
        cookie_agent_protocol::SESSION_TOOLS_SET_METHOD => {
            value(server.set_session_tools(decode(params)?, context).await?)
        }
        cookie_agent_protocol::RUNTIMES_GROUPS_METHOD => {
            value(server.runtime_groups(decode(params)?).await?)
        }
        "session.permission.set" => value(
            server
                .set_session_permission(decode(params)?, context)
                .await?,
        ),
        "session.permission.clear" => value(
            server
                .clear_session_permission(decode(params)?, context)
                .await?,
        ),
        "session.permission.preview" => {
            value(server.preview_session_permissions(decode(params)?).await?)
        }
        "skills.list" => value(server.list_skills(decode(params)?).await?),
        "skills.get" => value(server.get_skill(decode(params)?).await?),
        cookie_agent_protocol::SKILLS_UPDATE_METHOD => {
            value(server.update_skills(decode_default(params)?).await?)
        }
        cookie_agent_protocol::AGENTS_UPDATE_METHOD => {
            value(server.update_agents(decode_default(params)?).await?)
        }
        cookie_agent_protocol::AGENTS_DOCUMENTS_METHOD => {
            value(server.agent_documents(decode_default(params)?).await?)
        }
        cookie_agent_protocol::AGENTS_CUSTOMIZE_METHOD => {
            value(server.customize_agent(decode(params)?).await?)
        }
        cookie_agent_protocol::AGENTS_SET_ENABLED_METHOD => {
            value(server.set_agent_enabled(decode(params)?).await?)
        }
        cookie_agent_protocol::AGENTS_RESET_METHOD => {
            value(server.reset_agent(decode(params)?).await?)
        }
        cookie_agent_protocol::AGENTS_REPLACE_METHOD => {
            value(server.replace_agent(decode(params)?).await?)
        }
        cookie_agent_protocol::AGENTS_RESOLVED_METHOD => {
            value(server.resolved_agent(decode(params)?).await?)
        }
        "session.compact" => value(server.compact_session(decode(params)?, context).await?),
        "session.revert" => value(server.revert_session(decode(params)?, context).await?),
        cookie_agent_protocol::SESSION_DELETE_METHOD => {
            value(server.delete_session(decode(params)?, context).await?)
        }
        cookie_agent_protocol::SESSION_COMPACT_CANCEL_METHOD => {
            value(server.cancel_compaction(decode(params)?, context).await?)
        }
        cookie_agent_protocol::SESSION_HELD_RESUME_METHOD => {
            value(server.resume_held_session(decode(params)?, context).await?)
        }
        "session.fork" => value(server.fork_session(decode(params)?, context).await?),
        "run.start" => value(server.start_run(decode(params)?, context).await?),
        "run.steer" => value(server.steer_run(decode(params)?, context).await?),
        cookie_agent_protocol::SESSION_SELECT_MODEL_METHOD => {
            value(server.select_model(decode(params)?, context).await?)
        }
        cookie_agent_protocol::EVENTS_UNSUBSCRIBE_METHOD => {
            value(server.unsubscribe_events(decode(params)?, context).await?)
        }
        cookie_agent_protocol::SESSION_SUBMIT_INPUT_METHOD => {
            value(server.submit_input(decode(params)?, context).await?)
        }
        cookie_agent_protocol::SESSION_RECALL_INPUT_METHOD => {
            value(server.recall_input(decode(params)?, context).await?)
        }
        "run.cancel" => value(server.cancel_run(decode(params)?, context).await?),
        "events.subscribe" => {
            let params: cookie_agent_protocol::EventsSubscribeParams = decode(params)?;
            let view = params.view;
            let mut page = server.subscribe_events(params, context).await?;
            let audience = context.display_audience();
            for event in &mut page.events {
                *event = audience.stored(event);
            }
            if let Some(window) = &mut page.window {
                for event in &mut window.header {
                    *event = audience.stored(event);
                }
            }
            if sends_output_spans(context, view) {
                page.spans = take_output_spans(&mut page.events);
            }
            value(page)
        }
        cookie_agent_protocol::EVENTS_PAGE_METHOD => {
            let params: cookie_agent_protocol::EventsPageParams = decode(params)?;
            let view = params.view;
            let mut page = server.events_page(params).await?;
            let audience = context.display_audience();
            for event in page.events.iter_mut().chain(&mut page.header) {
                *event = audience.stored(event);
            }
            if sends_output_spans(context, view) {
                page.spans = take_output_spans(&mut page.events);
            }
            value(page)
        }
        cookie_agent_protocol::EVENT_READ_METHOD => {
            let mut read = server.read_event(decode(params)?).await?;
            if let Some(event) = &mut read.event {
                *event = context.display_audience().stored(event);
            }
            value(read)
        }
        "approval.respond" => value(server.respond_approval(decode(params)?, context).await?),
        cookie_agent_protocol::ELICITATION_RESPOND_METHOD => {
            value(server.respond_elicitation(decode(params)?).await?)
        }
        "approval.list" => value(server.list_approvals(decode(params)?).await?),
        "mcp.auth.begin" => value(server.begin_mcp_auth(decode(params)?).await?),
        "mcp.auth.complete" => value(server.complete_mcp_auth(decode(params)?).await?),
        "mcp.auth.cancel" => value(server.cancel_mcp_auth(decode(params)?).await?),
        cookie_agent_protocol::PROVIDER_AUTH_BEGIN_METHOD => {
            value(server.begin_provider_auth(decode(params)?).await?)
        }
        cookie_agent_protocol::PROVIDER_AUTH_COMPLETE_METHOD => {
            value(server.complete_provider_auth(decode(params)?).await?)
        }
        cookie_agent_protocol::PROVIDER_AUTH_CANCEL_METHOD => {
            value(server.cancel_provider_auth(decode(params)?).await?)
        }
        cookie_agent_protocol::SESSION_RUNTIME_ATTACH_METHOD => {
            value(server.attach_runtime(decode(params)?, context).await?)
        }
        cookie_agent_protocol::SESSION_RUNTIME_DETACH_METHOD => {
            value(server.detach_runtime(decode(params)?, context).await?)
        }
        cookie_agent_protocol::RUNTIMES_LIST_METHOD => {
            value(server.list_runtimes(decode_default(params)?).await?)
        }
        cookie_agent_protocol::SESSION_RUNTIMES_LIST_METHOD => {
            value(server.list_session_runtimes(decode(params)?).await?)
        }
        cookie_agent_protocol::RUNTIMES_RECONNECT_METHOD => {
            value(server.reconnect_runtime(decode(params)?).await?)
        }
        cookie_agent_protocol::RUNTIMES_CONNECT_METHOD => {
            value(server.connect_runtime(decode(params)?).await?)
        }
        cookie_agent_protocol::RUNTIMES_DISCONNECT_METHOD => {
            value(server.disconnect_runtime(decode(params)?).await?)
        }
        cookie_agent_protocol::RUNTIMES_AGENTS_LIST_METHOD => {
            value(server.list_runtime_agents(decode(params)?).await?)
        }
        cookie_agent_protocol::RUNTIMES_AGENTS_SET_METHOD => {
            value(server.set_runtime_agent(decode(params)?).await?)
        }
        cookie_agent_protocol::RUNTIMES_AGENTS_REMOVE_METHOD => {
            value(server.remove_runtime_agent(decode(params)?).await?)
        }
        cookie_agent_protocol::RUNTIMES_AGENTS_RENAME_METHOD => {
            value(server.rename_runtime_agent(decode(params)?).await?)
        }
        cookie_agent_protocol::MACHINES_LIST_METHOD => {
            value(server.list_machines(decode_default(params)?).await?)
        }
        cookie_agent_protocol::MACHINES_RENAME_METHOD => {
            value(server.rename_machine(decode(params)?).await?)
        }
        cookie_agent_protocol::MACHINES_ASSIGN_METHOD => {
            value(server.assign_machine(decode(params)?).await?)
        }
        cookie_agent_protocol::MACHINES_UNASSIGN_METHOD => {
            value(server.unassign_machine(decode(params)?).await?)
        }
        cookie_agent_protocol::MACHINES_MERGE_METHOD => {
            value(server.merge_machines(decode(params)?).await?)
        }
        cookie_agent_protocol::MACHINES_FORGET_METHOD => {
            value(server.forget_machine(decode(params)?).await?)
        }
        cookie_agent_protocol::MACHINES_FORGET_RUNTIME_METHOD => {
            value(server.forget_machine_runtime(decode(params)?).await?)
        }
        cookie_agent_protocol::MACHINES_RUNTIME_TOKEN_METHOD => {
            value(server.runtime_token(decode_default(params)?).await?)
        }
        cookie_agent_protocol::MEMORY_LIST_METHOD => {
            value(server.list_memory(decode_default(params)?).await?)
        }
        cookie_agent_protocol::MEMORY_READ_METHOD => {
            value(server.read_memory(decode(params)?).await?)
        }
        cookie_agent_protocol::MEMORY_WRITE_METHOD => {
            value(server.write_memory(decode(params)?).await?)
        }
        cookie_agent_protocol::MEMORY_DELETE_METHOD => {
            value(server.delete_memory(decode(params)?).await?)
        }
        cookie_agent_protocol::PROJECTS_LIST_METHOD => {
            value(server.list_projects(decode_default(params)?).await?)
        }
        cookie_agent_protocol::PROJECT_GET_METHOD => {
            value(server.get_project(decode(params)?).await?)
        }
        cookie_agent_protocol::PROJECT_CREATE_METHOD => {
            value(server.create_project(decode(params)?).await?)
        }
        cookie_agent_protocol::PROJECT_UPDATE_METHOD => {
            value(server.update_project(decode(params)?).await?)
        }
        cookie_agent_protocol::PROJECT_DELETE_METHOD => {
            value(server.delete_project(decode(params)?).await?)
        }
        cookie_agent_protocol::SESSION_PROJECT_SET_METHOD => {
            value(server.set_session_project(decode(params)?).await?)
        }
        cookie_agent_protocol::SESSION_AGENT_OPTION_SET_METHOD => {
            value(server.set_session_agent_option(decode(params)?).await?)
        }
        cookie_agent_protocol::CRONS_LIST_METHOD => {
            value(server.list_crons(decode_default(params)?).await?)
        }
        cookie_agent_protocol::CRONS_CREATE_METHOD => {
            value(server.create_cron(decode(params)?).await?)
        }
        cookie_agent_protocol::CRONS_UPDATE_METHOD => {
            value(server.update_cron(decode(params)?).await?)
        }
        cookie_agent_protocol::CRONS_DELETE_METHOD => {
            value(server.delete_cron(decode(params)?).await?)
        }
        cookie_agent_protocol::CRONS_RUN_METHOD => value(server.run_cron(decode(params)?).await?),
        cookie_agent_protocol::WEBHOOKS_LIST_METHOD => {
            value(server.list_webhooks(decode_default(params)?).await?)
        }
        cookie_agent_protocol::FORWARDS_LIST_METHOD => {
            value(server.list_forwards(decode_default(params)?).await?)
        }
        cookie_agent_protocol::FORWARD_CREATE_METHOD => {
            value(server.create_forward(decode(params)?).await?)
        }
        cookie_agent_protocol::FORWARD_UPDATE_METHOD => {
            value(server.update_forward(decode(params)?).await?)
        }
        cookie_agent_protocol::FORWARD_DELETE_METHOD => {
            value(server.delete_forward(decode(params)?).await?)
        }
        cookie_agent_protocol::WEBHOOKS_CREATE_METHOD => {
            value(server.create_webhook(decode(params)?).await?)
        }
        cookie_agent_protocol::WEBHOOKS_UPDATE_METHOD => {
            value(server.update_webhook(decode(params)?).await?)
        }
        cookie_agent_protocol::WEBHOOKS_DELETE_METHOD => {
            value(server.delete_webhook(decode(params)?).await?)
        }
        cookie_agent_protocol::WEBHOOKS_ROTATE_METHOD => {
            value(server.rotate_webhook(decode(params)?).await?)
        }
        cookie_agent_protocol::WEBHOOKS_SECRET_METHOD => {
            value(server.webhook_secret(decode(params)?).await?)
        }
        cookie_agent_protocol::WEBHOOKS_EVENT_METHOD => {
            value(server.webhook_event(decode(params)?).await?)
        }
        cookie_agent_protocol::WEBHOOKS_TEST_METHOD => {
            value(server.test_webhook(decode(params)?).await?)
        }
        cookie_agent_protocol::NOTIFICATIONS_GET_METHOD => {
            value(server.get_notifications(decode_default(params)?).await?)
        }
        cookie_agent_protocol::NOTIFICATIONS_SUBSCRIBE_METHOD => value(
            server
                .subscribe_notifications(decode(params)?, context)
                .await?,
        ),
        cookie_agent_protocol::NOTIFICATIONS_UNSUBSCRIBE_METHOD => {
            value(server.unsubscribe_notifications(decode(params)?).await?)
        }
        cookie_agent_protocol::NOTIFICATIONS_TEST_METHOD => {
            value(server.test_notifications(decode(params)?).await?)
        }
        cookie_agent_protocol::CLIENT_PRESENCE_METHOD => {
            value(server.set_client_presence(decode(params)?, context).await?)
        }
        cookie_agent_protocol::SESSION_UNREAD_SET_METHOD => {
            let params: cookie_agent_protocol::SessionUnreadSetParams = decode(params)?;
            if params.session_ids.is_empty()
                || params.session_ids.len() > cookie_agent_protocol::MAX_UNREAD_SET_SESSIONS
            {
                return Err(ServerFault::invalid_params(format!(
                    "session_ids must name 1 to {} sessions",
                    cookie_agent_protocol::MAX_UNREAD_SET_SESSIONS
                )));
            }
            value(server.set_session_unread(params).await?)
        }
        cookie_agent_protocol::SESSION_PIN_SET_METHOD => {
            let params: cookie_agent_protocol::SessionPinSetParams = decode(params)?;
            if params.session_ids.is_empty()
                || params.session_ids.len() > cookie_agent_protocol::MAX_PIN_SET_SESSIONS
            {
                return Err(ServerFault::invalid_params(format!(
                    "session_ids must name 1 to {} sessions",
                    cookie_agent_protocol::MAX_PIN_SET_SESSIONS
                )));
            }
            value(server.set_session_pinned(params).await?)
        }
        cookie_agent_protocol::PLUGINS_LIST_METHOD => {
            value(server.list_plugins(decode_default(params)?).await?)
        }
        cookie_agent_protocol::PLUGINS_RESTART_METHOD => {
            value(server.restart_plugin(decode(params)?).await?)
        }
        cookie_agent_protocol::PLUGINS_SETTINGS_GET_METHOD => {
            value(server.get_plugin_settings(decode(params)?).await?)
        }
        cookie_agent_protocol::PLUGINS_SETTINGS_SET_METHOD => {
            value(server.set_plugin_settings(decode(params)?).await?)
        }
        cookie_agent_protocol::CONFIG_RELOAD_METHOD => {
            value(server.reload_config(decode_default(params)?).await?)
        }
        cookie_agent_protocol::CONFIG_GET_METHOD => {
            value(server.get_config(decode_default(params)?).await?)
        }
        cookie_agent_protocol::CONFIG_APPLY_METHOD => {
            value(server.apply_config(decode(params)?).await?)
        }
        cookie_agent_protocol::DAEMON_RESTART_METHOD => value(
            server
                .restart_daemon(decode_default(params)?, context)
                .await?,
        ),
        cookie_agent_protocol::ONBOARDING_GET_METHOD => {
            value(server.get_onboarding(decode_default(params)?).await?)
        }
        cookie_agent_protocol::ONBOARDING_PREVIEW_METHOD => {
            value(server.preview_onboarding(decode_default(params)?).await?)
        }
        cookie_agent_protocol::ONBOARDING_RUN_METHOD => {
            value(server.run_onboarding(decode(params)?).await?)
        }
        cookie_agent_protocol::ACP_CHECK_METHOD => {
            value(server.check_acp_agent(decode(params)?).await?)
        }
        cookie_agent_protocol::RUN_TOOL_BACKGROUND_METHOD => {
            value(server.background_tool(decode(params)?, context).await?)
        }
        cookie_agent_protocol::SESSION_BACKGROUND_LIST_METHOD => {
            value(server.list_background(decode(params)?).await?)
        }
        cookie_agent_protocol::SESSION_BACKGROUND_STOP_METHOD => {
            value(server.stop_background(decode(params)?, context).await?)
        }
        cookie_agent_protocol::SESSION_BACKGROUND_FORGET_METHOD => {
            value(server.forget_background(decode(params)?).await?)
        }
        "mcp.server.list" => value(server.list_mcp_servers(decode_default(params)?).await?),
        "mcp.server.add" => value(server.add_mcp_server(decode(params)?).await?),
        "mcp.server.edit" => value(server.edit_mcp_server(decode(params)?).await?),
        "mcp.server.remove" => value(server.remove_mcp_server(decode(params)?).await?),
        "mcp.server.set_enabled" => value(server.set_mcp_server_enabled(decode(params)?).await?),
        cookie_agent_protocol::MCP_SERVER_RENAME_METHOD => {
            value(server.rename_mcp_server(decode(params)?).await?)
        }
        "mcp.server.reconnect" => value(server.reconnect_mcp_server(decode(params)?).await?),
        "mcp.server.persist" => value(server.persist_mcp_server(decode(params)?).await?),
        cookie_agent_protocol::ARTIFACT_UPLOAD_BEGIN_METHOD => {
            value(server.begin_upload(decode(params)?, context).await?)
        }
        cookie_agent_protocol::ARTIFACT_UPLOAD_CHUNK_METHOD => {
            value(server.upload_chunk(decode(params)?, context).await?)
        }
        cookie_agent_protocol::ARTIFACT_UPLOAD_FINISH_METHOD => {
            value(server.finish_upload(decode(params)?, context).await?)
        }
        cookie_agent_protocol::ARTIFACT_UPLOAD_CANCEL_METHOD => {
            value(server.cancel_upload(decode(params)?, context).await?)
        }
        cookie_agent_protocol::SPEECH_TRANSCRIBE_BEGIN_METHOD => {
            value(server.begin_transcription(decode(params)?, context).await?)
        }
        cookie_agent_protocol::SPEECH_TRANSCRIBE_CHUNK_METHOD => {
            value(server.transcription_chunk(decode(params)?, context).await?)
        }
        cookie_agent_protocol::SPEECH_TRANSCRIBE_FINISH_METHOD => value(
            server
                .finish_transcription(decode(params)?, context)
                .await?,
        ),
        cookie_agent_protocol::SPEECH_TRANSCRIBE_CANCEL_METHOD => value(
            server
                .cancel_transcription(decode(params)?, context)
                .await?,
        ),
        cookie_agent_protocol::ARTIFACT_READ_METHOD => {
            value(server.read_artifact(decode(params)?).await?)
        }
        cookie_agent_protocol::ARTIFACT_MANIFEST_METHOD => {
            value(server.artifact_manifest(decode(params)?).await?)
        }
        cookie_agent_protocol::CONTENT_URLS_METHOD => {
            let params: cookie_agent_protocol::ContentUrlsParams = decode(params)?;
            if params.targets.len() > cookie_agent_protocol::CONTENT_URLS_MAX {
                return Err(ServerFault::invalid_params(format!(
                    "at most {} targets",
                    cookie_agent_protocol::CONTENT_URLS_MAX
                )));
            }
            value(server.content_urls(params, context).await?)
        }
        cookie_agent_protocol::ASSET_MANIFEST_METHOD => {
            value(server.asset_manifest(decode(params)?).await?)
        }
        cookie_agent_protocol::FILES_LIST_METHOD => {
            value(server.files_list(decode(params)?).await?)
        }
        cookie_agent_protocol::FILES_READ_METHOD => {
            value(server.files_read(decode(params)?).await?)
        }
        cookie_agent_protocol::FILES_URLS_METHOD => {
            let params: cookie_agent_protocol::FilesUrlsParams = decode(params)?;
            if params.items.len() > cookie_agent_protocol::FILES_URLS_MAX {
                return Err(ServerFault::invalid_params(format!(
                    "at most {} items",
                    cookie_agent_protocol::FILES_URLS_MAX
                )));
            }
            value(server.files_urls(params).await?)
        }
        cookie_agent_protocol::FILES_MKDIR_METHOD => {
            value(server.files_mkdir(decode(params)?).await?)
        }
        cookie_agent_protocol::FILES_SAVE_ASSET_METHOD => {
            value(server.files_save_asset(decode(params)?).await?)
        }
        cookie_agent_protocol::FILES_COPY_METHOD => {
            value(server.files_copy(decode(params)?, context).await?)
        }
        cookie_agent_protocol::FILES_MOVE_METHOD => {
            value(server.files_move(decode(params)?, context).await?)
        }
        cookie_agent_protocol::FILES_UPLOAD_BEGIN_METHOD => {
            value(server.files_upload_begin(decode(params)?, context).await?)
        }
        cookie_agent_protocol::FILES_UPLOAD_CHUNK_METHOD => {
            value(server.files_upload_chunk(decode(params)?, context).await?)
        }
        cookie_agent_protocol::FILES_UPLOAD_FINISH_METHOD => {
            value(server.files_upload_finish(decode(params)?, context).await?)
        }
        cookie_agent_protocol::FILES_OP_RESOLVE_METHOD => {
            value(server.files_op_resolve(decode(params)?, context).await?)
        }
        cookie_agent_protocol::FILES_OP_CANCEL_METHOD => {
            value(server.files_op_cancel(decode(params)?, context).await?)
        }
        cookie_agent_protocol::FILES_OPS_METHOD => {
            value(server.files_ops(decode(params)?, context).await?)
        }
        cookie_agent_protocol::FILES_WRITE_METHOD => {
            value(server.files_write(decode(params)?).await?)
        }
        cookie_agent_protocol::FILES_RENAME_METHOD => {
            value(server.files_rename(decode(params)?).await?)
        }
        cookie_agent_protocol::FILES_REMOVE_METHOD => {
            value(server.files_remove(decode(params)?).await?)
        }
        cookie_agent_protocol::ARTIFACT_THUMBNAIL_METHOD => {
            value(server.artifact_thumbnail(decode(params)?).await?)
        }
        cookie_agent_protocol::ATTACHMENT_DELIVERY_METHOD => {
            value(server.attachment_delivery(decode(params)?).await?)
        }
        cookie_agent_protocol::ASSETS_LIST_METHOD => {
            value(server.list_assets(decode(params)?).await?)
        }
        cookie_agent_protocol::ASSETS_SEARCH_METHOD => {
            value(server.search_assets(decode(params)?).await?)
        }
        cookie_agent_protocol::ATTACHMENT_DECIDE_METHOD => {
            value(server.decide_attachment(decode(params)?).await?)
        }
        cookie_agent_protocol::ATTACHMENT_SAVE_ASSET_METHOD => {
            value(server.save_attachment_asset(decode(params)?).await?)
        }
        cookie_agent_protocol::ASSET_GET_METHOD => value(server.get_asset(decode(params)?).await?),
        cookie_agent_protocol::ASSET_THUMBNAIL_METHOD => {
            value(server.asset_thumbnail(decode(params)?).await?)
        }
        cookie_agent_protocol::ASSET_READ_METHOD => {
            let params: cookie_agent_protocol::AssetReadParams = decode(params)?;
            if params.length == 0 || params.length > cookie_agent_protocol::ASSET_CHUNK_BYTES {
                return Err(ServerFault::invalid_params(format!(
                    "length must be 1 to {} bytes",
                    cookie_agent_protocol::ASSET_CHUNK_BYTES
                )));
            }
            value(server.read_asset(params).await?)
        }
        cookie_agent_protocol::ASSET_RENAME_METHOD => {
            let params: cookie_agent_protocol::AssetRenameParams = decode(params)?;
            if !cookie_agent_protocol::is_asset_title(&params.title) {
                return Err(ServerFault::invalid_params(format!(
                    "title must be 1 to {} characters on one line",
                    cookie_agent_protocol::ASSET_TITLE_MAX_CHARS
                )));
            }
            value(server.rename_asset(params).await?)
        }
        cookie_agent_protocol::ASSET_DELETE_METHOD => {
            value(server.delete_asset(decode(params)?).await?)
        }
        cookie_agent_protocol::SHARES_LIST_METHOD => {
            value(server.list_shares(decode(params)?).await?)
        }
        cookie_agent_protocol::STAR_STATUS_METHOD => {
            value(server.star_status(decode(params)?).await?)
        }
        cookie_agent_protocol::STAR_ANSWER_METHOD => {
            value(server.star_answer(decode(params)?).await?)
        }
        cookie_agent_protocol::SHARE_CREATE_METHOD => {
            value(server.create_share(decode(params)?).await?)
        }
        cookie_agent_protocol::SHARE_UPDATE_METHOD => {
            let params: cookie_agent_protocol::ShareUpdateParams = decode(params)?;
            if params
                .title
                .as_deref()
                .is_some_and(|title| !cookie_agent_protocol::is_asset_title(title))
            {
                return Err(ServerFault::invalid_params(format!(
                    "title must be 1 to {} characters on one line",
                    cookie_agent_protocol::ASSET_TITLE_MAX_CHARS
                )));
            }
            value(server.update_share(params).await?)
        }
        cookie_agent_protocol::SESSION_SHARE_CREATE_METHOD => {
            value(server.create_session_share(decode(params)?).await?)
        }
        cookie_agent_protocol::FORWARD_SHARE_CREATE_METHOD => {
            value(server.create_forward_share(decode(params)?).await?)
        }
        cookie_agent_protocol::SESSION_SHARE_UPDATE_METHOD => {
            value(server.update_session_share(decode(params)?).await?)
        }
        cookie_agent_protocol::SHARE_REVOKE_METHOD => {
            value(server.revoke_share(decode(params)?).await?)
        }
        cookie_agent_protocol::SHARES_REVOKE_ALL_METHOD => {
            value(server.revoke_all_shares(decode(params)?).await?)
        }
        cookie_agent_protocol::RUNTIME_SNAPSHOT_GET_METHOD if has_request_id => {
            value(server.runtime_snapshot(decode_default(params)?).await?)
        }
        cookie_agent_protocol::PROVIDER_CONNECT_METHOD if has_request_id => {
            value(server.connect_provider(decode(params)?).await?)
        }
        cookie_agent_protocol::PROVIDER_DISCONNECT_METHOD if has_request_id => {
            value(server.disconnect_provider(decode(params)?).await?)
        }
        cookie_agent_protocol::RUNTIME_SNAPSHOT_GET_METHOD
        | cookie_agent_protocol::PROVIDER_CONNECT_METHOD
        | cookie_agent_protocol::PROVIDER_DISCONNECT_METHOD => Err(ServerFault::from_error(
            cookie_agent_protocol::errors::REQUEST_ID_REQUIRED
                .error()
                .field("method", method)
                .build(),
        )),
        _ => Err(ServerFault::method_not_found(method)),
    }
}

/// Params are commands: a member the method's schema does not list is
/// refused with its JSON path, even inside a type that also flows as
/// information and ignores unknown members there ([`cookie_agent_protocol::strict`]).
fn decode<T>(params: Option<Value>) -> Result<T, ServerFault>
where
    T: serde::de::DeserializeOwned + schemars::JsonSchema + 'static,
{
    cookie_agent_protocol::strict::decode_command(params.unwrap_or(Value::Null))
        .map_err(command_fault)
}

fn decode_default<T>(params: Option<Value>) -> Result<T, ServerFault>
where
    T: serde::de::DeserializeOwned + schemars::JsonSchema + Default + 'static,
{
    match params {
        Some(params) => decode(Some(params)),
        None => Ok(T::default()),
    }
}

fn command_fault(error: cookie_agent_protocol::strict::CommandDecodeError) -> ServerFault {
    ServerFault::from_error(error.to_rpc_error())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSessionRenameParams {
    session_id: SessionId,
    client_rename_id: ClientRenameId,
    change: RawSessionRenameChange,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum RawSessionRenameChange {
    Set { title: String },
    Clear,
    Reset,
}

fn decode_rename(params: Option<Value>) -> Result<SessionRenameParams, ServerFault> {
    let params = params.unwrap_or(Value::Null);
    cookie_agent_protocol::strict::check_command_params::<SessionRenameParams>(&params)
        .map_err(command_fault)?;
    if let Ok(request) = serde_json::from_value::<SessionRenameParams>(params.clone()) {
        return Ok(request);
    }
    if serde_json::to_vec(&params)
        .map_err(|error| ServerFault::invalid_params(error.to_string()))?
        .len()
        > MAX_RAW_RENAME_PARAMS_BYTES
    {
        return Err(ServerFault::invalid_params("the params are too large"));
    }
    let raw: RawSessionRenameParams = serde_json::from_value(params)
        .map_err(|error| ServerFault::invalid_params(error.to_string()))?;
    let invalid_title = rename_invalid_title(&raw);
    let change = match raw.change {
        RawSessionRenameChange::Set { title } => SessionRenameChange::Set {
            title: SessionTitle::new(title).map_err(|_| invalid_title)?,
        },
        RawSessionRenameChange::Clear => SessionRenameChange::Clear,
        RawSessionRenameChange::Reset => SessionRenameChange::Reset,
    };
    Ok(SessionRenameParams {
        session_id: raw.session_id,
        client_rename_id: raw.client_rename_id,
        change,
    })
}

fn rename_invalid_title(raw: &RawSessionRenameParams) -> ServerFault {
    ServerFault::from_error(
        cookie_agent_protocol::errors::INVALID_TITLE
            .error()
            .field("session_id", raw.session_id)
            .build(),
    )
}

/// Whether a history answer in `view` sends the display texts that repeat
/// their tool result's output as ranges of it: in the display view, to a
/// client of [`cookie_agent_protocol::HISTORY_DELTA_SINCE`] or newer.
fn sends_output_spans(context: &ServerContext, view: cookie_agent_protocol::EventsView) -> bool {
    output_spans_for(context.client_version(), view)
}

fn output_spans_for(
    client: cookie_agent_protocol::SemVer,
    view: cookie_agent_protocol::EventsView,
) -> bool {
    !view.is_full() && client.minor() >= cookie_agent_protocol::HISTORY_DELTA_SINCE.minor()
}

/// Leaves the display texts of `events` that repeat their tool result's
/// output empty, and returns the spans that name them.
fn take_output_spans(
    events: &mut [std::sync::Arc<cookie_agent_protocol::StoredEvent>],
) -> Vec<cookie_agent_protocol::OutputSpan> {
    let mut spans = Vec::new();
    for event in events {
        if let Some((spanned, event_spans)) =
            cookie_agent_protocol::display_view::output_spans(event)
        {
            *event = std::sync::Arc::new(spanned);
            spans.extend(event_spans);
        }
    }
    spans
}

/// A result serialized once, to the text its response frame embeds.
fn value<T: Serialize>(result: T) -> Result<Box<RawValue>, ServerFault> {
    serde_json::value::to_raw_value(&result).map_err(|_| ServerFault::internal())
}

enum Incoming {
    Request {
        id: JsonRpcId,
        method: String,
        params: Option<Value>,
    },
    Notification {
        method: String,
        params: Option<Value>,
    },
}

/// Parses a request frame. The frame's own buffer is wiped once parsed: a
/// `provider.connect` request carries credentials, and the typed params that
/// end up holding them zeroize when dropped.
fn parse_incoming(frame: MessageFrame) -> Result<Value, ServerFault> {
    let parsed = match frame {
        MessageFrame::Value(value) => return Ok(value),
        MessageFrame::Text(mut text) => {
            let parsed = serde_json::from_str(&text);
            text.zeroize();
            parsed
        }
        MessageFrame::Bytes(bytes) => {
            let parsed = serde_json::from_slice(&bytes);
            // Shared bytes another holder still reads are left alone.
            if let Ok(mut owned) = bytes.try_into_mut() {
                owned.as_mut().zeroize();
            }
            parsed
        }
    };
    parsed.map_err(|error| {
        ServerFault::registry(
            &cookie_agent_protocol::errors::PARSE_FAILED,
            error.to_string(),
        )
    })
}

fn classify_incoming(value: Value) -> Result<Incoming, ServerFault> {
    let object = value.as_object().ok_or_else(|| {
        ServerFault::registry(
            &cookie_agent_protocol::errors::INVALID_MESSAGE,
            "a batch or scalar is not a request",
        )
    })?;
    if object.contains_key("id") {
        let request: Request = serde_json::from_value(value).map_err(|_| {
            ServerFault::registry(
                &cookie_agent_protocol::errors::INVALID_MESSAGE,
                "invalid JSON-RPC request envelope",
            )
        })?;
        if request.method.is_empty() {
            return Err(ServerFault::registry(
                &cookie_agent_protocol::errors::INVALID_MESSAGE,
                "method must be non-empty",
            ));
        }
        Ok(Incoming::Request {
            id: request.id,
            method: request.method,
            params: request.params,
        })
    } else {
        let notification: Notification = serde_json::from_value(value).map_err(|_| {
            ServerFault::registry(
                &cookie_agent_protocol::errors::INVALID_MESSAGE,
                "invalid JSON-RPC notification envelope",
            )
        })?;
        if notification.method.is_empty() {
            return Err(ServerFault::registry(
                &cookie_agent_protocol::errors::INVALID_MESSAGE,
                "method must be non-empty",
            ));
        }
        Ok(Incoming::Notification {
            method: notification.method,
            params: notification.params,
        })
    }
}

/// Reads the client's version from the raw params before anything else, so
/// a client of another version is answered with `unsupported_protocol`
/// naming both, then decodes the rest as a command.
fn decode_handshake(params: Option<Value>) -> Result<ClientHello, ServerFault> {
    let params = params.unwrap_or(Value::Null);
    cookie_agent_protocol::negotiate_version(
        cookie_agent_protocol::CLIENT_PROTOCOL_VERSION,
        &params,
    )
    .map_err(|refusal| ServerFault::from_error(refusal.to_rpc_error()))?;
    decode(Some(params))
}

fn handshake_required() -> ServerFault {
    ServerFault::from_error(
        cookie_agent_protocol::errors::HANDSHAKE_FIRST
            .error()
            .build(),
    )
}

fn unauthenticated() -> ServerFault {
    ServerFault::from_error(
        cookie_agent_protocol::errors::NOT_AUTHENTICATED
            .error()
            .build(),
    )
}

/// A success response borrowing its id and its already-serialized result.
#[derive(Serialize)]
struct SuccessResponseRef<'a> {
    jsonrpc: JsonRpcVersion,
    id: &'a JsonRpcId,
    result: &'a RawValue,
}

/// Wraps an already-serialized result without re-serializing it: a replay
/// page can run to megabytes, and it is copied into the frame as text.
fn success_response(id: &JsonRpcId, result: &RawValue) -> Result<String, TransportError> {
    Ok(serde_json::to_string(&SuccessResponseRef {
        jsonrpc: JsonRpcVersion::current(),
        id,
        result,
    })?)
}

fn error_response(id: Option<JsonRpcId>, fault: ServerFault) -> Result<String, TransportError> {
    match id {
        Some(id) => Ok(serde_json::to_string(&Response::Error(ErrorResponse {
            jsonrpc: JsonRpcVersion::current(),
            id,
            error: JsonRpcError {
                code: fault.code,
                message: fault.message.into_owned(),
                data: fault.data,
            },
        }))?),
        None => Ok(json!({
            "jsonrpc": "2.0",
            "id": null,
            "error": { "code": fault.code, "message": fault.message, "data": fault.data },
        })
        .to_string()),
    }
}

#[cfg(test)]
mod tests;
