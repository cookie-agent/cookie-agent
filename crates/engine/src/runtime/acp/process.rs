//! ACP agent processes (`docs/site/specs/acp-agents.md` section 7).
//!
//! One process per agent and root session on a runtime (one per agent on
//! older runtimes): started on first use with `agent/start`, initialized over ACP,
//! and stopped after `[acp] idle_shutdown_ms` with no run in progress, when
//! its runtime's connection ends, or when it exits. The engine speaks ACP to
//! it through a [`Peer`] whose frames travel as `agent/message`
//! notifications of the runtime connection: [`RelayHandler`] hands each
//! message from the runtime to its process.
//!
//! Each live ACP session has a channel the process routes the session's
//! `session/update` notifications and `session/request_permission`
//! requests to; the runner of the session's turn reads it.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use cookie_agent_protocol::{MessageFrame, SessionId, Transport, TransportError};
use cookie_agent_runtime_api::{
    protocol::{
        AgentExitedParams, AgentMcpClosedParams, AgentMcpParams, AgentMessageParams, AgentRef,
        Empty, method,
    },
    rpc::{Incoming, IncomingRequest, Peer, RpcError},
};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::wire;
use crate::runtime_snapshot::RuntimeAgent;
use crate::runtimes::RuntimeClient;

/// The most sessions whose updates a process keeps before they are routed,
/// and the most updates it keeps of each.
const MAX_EARLY_SESSIONS: usize = 64;
const MAX_EARLY_UPDATES: usize = 256;

/// How long the runtime gets to start an agent and the agent to answer
/// `initialize`.
pub(crate) const START_TIMEOUT: Duration = Duration::from_secs(60);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What a process routes to the runner of one of its sessions.
pub(crate) enum SessionEvent {
    /// A `session/update`'s `update`.
    Update(Value),
    /// A `session/request_permission` to answer.
    Permission(Box<wire::PermissionRequest>, IncomingRequest),
    /// A call of one of cookie's tools through the MCP bridge, to run as a
    /// call of the agent's turn; `reply` takes the MCP `tools/call` result.
    BridgeCall {
        /// The tool that runs.
        name: String,
        /// The name the agent called it by, which its reports carry:
        /// `tool_call` for a call that runs another tool.
        reported: String,
        arguments: Value,
        /// The agent's ID of the call it stands for, when the bridge knows
        /// which of the session's reported calls that is.
        call: Option<String>,
        /// It stands for a call one of the agent's own subagents reported,
        /// which it runs here: no report of this session's will claim it.
        for_subagent: bool,
        reply: tokio::sync::oneshot::Sender<Value>,
        /// Resolves when the bridge hands the response to the runtime, or
        /// drops if that response cannot be sent.
        response_sent: tokio::sync::oneshot::Receiver<()>,
    },
    /// An `elicitation/create` to ask the user.
    Elicitation(Box<super::elicitation::Create>, IncomingRequest),
}

/// A process by runtime and the agent's ID on it.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct ProcessKey {
    pub runtime: String,
    pub agent: String,
    /// The root session, absent for a shared process or a sessionless check.
    pub owner: Option<SessionId>,
}

/// One running agent.
pub(crate) struct AgentProcess {
    pub key: ProcessKey,
    pub reference: AgentRef,
    pub client: RuntimeClient,
    pub peer: Peer,
    /// Frames from the runtime, to the peer.
    frames: mpsc::UnboundedSender<Value>,
    /// What the agent answered `initialize` with.
    init: std::sync::OnceLock<wire::InitializeResponse>,
    /// The live sessions' channels, by ACP session ID.
    sessions: Mutex<HashMap<String, mpsc::UnboundedSender<SessionEvent>>>,
    /// Updates of sessions not routed yet, such as the commands an agent
    /// announces right after answering `session/new`, and the requests of
    /// an expected subagent: they go to the session's channel once it is
    /// routed.
    early: Mutex<HashMap<String, Vec<SessionEvent>>>,
    /// The agent's subagent sessions it announced (`subagent_update`) that
    /// are not routed yet: their requests wait for the route rather than
    /// being answered at once.
    expected: Mutex<HashSet<String>>,
    /// A child ID names a cookie session only within this agent process.
    pub(super) subagents: Mutex<HashMap<String, SessionId>>,
    /// The agent's reports of its calls of cookie's tools, read as they are
    /// routed, ahead of any runner: which session a bridge call is
    /// (`super::mcp`).
    pub(crate) bridge_sightings: Mutex<Vec<super::mcp::BridgeSighting>>,
    /// Signalled when a report joins `bridge_sightings`.
    pub(crate) sighted: tokio::sync::Notify,
    /// Cancelled when the process is gone.
    pub exited: CancellationToken,
    exit_reason: Mutex<Option<String>>,
    /// Asks the dispatcher to answer once it has routed every message that
    /// arrived before.
    barriers: mpsc::UnboundedSender<tokio::sync::oneshot::Sender<()>>,
    barrier_queue: Mutex<Option<mpsc::UnboundedReceiver<tokio::sync::oneshot::Sender<()>>>>,
    /// URL questions waiting on the user, by the agent's elicitation ID.
    pub(crate) url_completions: super::elicitation::UrlCompletions,
    /// Runs in progress.
    busy: AtomicUsize,
    /// Bumped whenever the process is used, so an idle timer that started
    /// before knows it is stale.
    used: AtomicU64,
    /// Whether the agent's `session/fork` takes a fork point, once asked
    /// (`Engine::probe_fork_point`).
    pub fork_point: std::sync::OnceLock<bool>,
    /// Whether that question was asked or is being asked.
    pub fork_probe: std::sync::atomic::AtomicBool,
}

impl AgentProcess {
    /// What the agent answered `initialize` with.
    pub(crate) fn init(&self) -> &wire::InitializeResponse {
        static NONE: std::sync::OnceLock<wire::InitializeResponse> = std::sync::OnceLock::new();
        self.init
            .get()
            .unwrap_or_else(|| NONE.get_or_init(wire::InitializeResponse::default))
    }

    /// Why the process is gone, once it is.
    pub(crate) fn exit_reason(&self) -> Option<String> {
        lock(&self.exit_reason).clone()
    }

    /// Ends the process's life on the engine's side for `reason`.
    fn gone(&self, reason: String) {
        lock(&self.exit_reason).get_or_insert(reason.clone());
        self.peer.close_with(reason);
        self.exited.cancel();
        lock(&self.sessions).clear();
        lock(&self.early).clear();
        lock(&self.expected).clear();
        lock(&self.subagents).clear();
        lock(&self.bridge_sightings).clear();
    }

    /// Whether the agent announced a subagent cookie has not routed yet.
    pub(crate) fn expects_subagents(&self) -> bool {
        !lock(&self.expected).is_empty()
    }

    /// Routes session `session`'s updates and permission requests to the
    /// returned channel, replacing an earlier route.
    pub(crate) fn route(&self, session: &str) -> mpsc::UnboundedReceiver<SessionEvent> {
        let (sender, receiver) = mpsc::unbounded_channel();
        // Held across the drain and the insert, in `deliver`'s order
        // (sessions, then early): an update delivered in between would
        // otherwise find no route and wait in `early` for good.
        let mut sessions = lock(&self.sessions);
        for event in lock(&self.early).remove(session).unwrap_or_default() {
            let _ = sender.send(event);
        }
        lock(&self.expected).remove(session);
        sessions.insert(session.to_owned(), sender);
        receiver
    }

    /// Waits until every message the agent sent before now is routed to
    /// its session, such as the updates before a prompt's answer.
    pub(crate) async fn flush(&self) {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        if self.barriers.send(sender).is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(5), receiver).await;
        }
    }

    /// Stops routing session `session`.
    pub(crate) fn unroute(&self, session: &str) {
        lock(&self.sessions).remove(session);
        lock(&self.subagents).remove(session);
    }

    /// Hands `event` to the runner of session `session`; the event back when
    /// the session is not routed.
    pub(crate) fn send_to(&self, session: &str, event: SessionEvent) -> Result<(), SessionEvent> {
        match lock(&self.sessions).get(session) {
            Some(sender) => sender.send(event).map_err(|error| error.0),
            None => Err(event),
        }
    }

    fn deliver(&self, session: &str, event: SessionEvent) -> Result<(), SessionEvent> {
        match lock(&self.sessions).get(session) {
            Some(sender) => sender.send(event).map_err(|error| error.0),
            None => {
                // A subagent's request waits for its session's route; any
                // other session's has no one to answer it.
                let waits = matches!(event, SessionEvent::Update(_))
                    || lock(&self.expected).contains(session);
                if !waits {
                    return Err(event);
                }
                let mut early = lock(&self.early);
                if early.len() < MAX_EARLY_SESSIONS || early.contains_key(session) {
                    let events = early.entry(session.to_owned()).or_default();
                    if events.len() < MAX_EARLY_UPDATES {
                        events.push(event);
                        return Ok(());
                    }
                }
                match event {
                    SessionEvent::Update(_) => Ok(()),
                    other => Err(other),
                }
            }
        }
    }
}

impl ProcessUse {
    /// A use of `process` that keeps it from idling out while it is held.
    pub(crate) fn hold(process: &Arc<AgentProcess>, inner: &Arc<super::super::Inner>) -> Self {
        process.busy.fetch_add(1, Ordering::AcqRel);
        process.used.fetch_add(1, Ordering::AcqRel);
        Self {
            process: Arc::clone(process),
            processes: Arc::downgrade(inner),
        }
    }
}

/// Keeps a process from idling out while a run uses it.
pub(crate) struct ProcessUse {
    pub(super) process: Arc<AgentProcess>,
    processes: Weak<super::super::Inner>,
}

impl Drop for ProcessUse {
    fn drop(&mut self) {
        if self.process.busy.fetch_sub(1, Ordering::AcqRel) != 1 {
            return;
        }
        let stamp = self.process.used.fetch_add(1, Ordering::AcqRel) + 1;
        let Some(inner) = self.processes.upgrade() else {
            return;
        };
        let idle = inner.config.load().runtime.acp.idle_shutdown();
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let process = Arc::clone(&self.process);
        let weak = self.processes.clone();
        handle.spawn(async move {
            tokio::select! {
                () = tokio::time::sleep(idle) => {}
                () = process.exited.cancelled() => return,
            }
            if let Some(inner) = weak.upgrade() {
                let processes = &inner.acp.processes;
                let _gate = processes.gate(&process.key).await;
                if process.busy.load(Ordering::Acquire) == 0
                    && process.used.load(Ordering::Acquire) == stamp
                {
                    processes.stop(&process, "idle").await;
                }
            }
        });
    }
}

/// Every agent process of the engine.
#[derive(Default)]
pub(crate) struct Processes {
    running: Mutex<HashMap<ProcessKey, Arc<AgentProcess>>>,
    /// Serializes acquiring and stopping the same process, not other roots.
    starting: Mutex<HashMap<ProcessKey, Arc<tokio::sync::Mutex<()>>>>,
    /// The ACP session each cookie session talks in, while its process
    /// lives.
    pub(crate) sessions: Mutex<HashMap<SessionId, super::runner::LiveSession>>,
    /// The cookie sessions whose ACP session is closing, each with a gate
    /// held until it closed: the session opens no other before.
    pub(crate) closing: Mutex<HashMap<SessionId, Arc<tokio::sync::Mutex<()>>>>,
    /// Which cookie session each MCP bridge serves, and its open
    /// connections, by runtime connection and bridge.
    pub(crate) bridges: Mutex<HashMap<super::mcp::BridgeKey, super::mcp::Bridge>>,
    /// What wakes the runner of a session's turn when the session takes
    /// input to steer, while that turn can steer its agent.
    steering: Mutex<HashMap<SessionId, Arc<tokio::sync::Notify>>>,
}

impl Processes {
    /// Registers `session`'s turn for steering wake-ups; the returned
    /// notify fires when the session takes input to steer.
    pub(crate) fn watch_steering(&self, session: SessionId) -> Arc<tokio::sync::Notify> {
        Arc::clone(lock(&self.steering).entry(session).or_default())
    }

    pub(crate) fn unwatch_steering(&self, session: SessionId) {
        lock(&self.steering).remove(&session);
    }

    /// Wakes the turn of `session` that steers its agent, if one runs.
    pub(crate) fn steering_input(&self, session: SessionId) {
        if let Some(notify) = lock(&self.steering).get(&session) {
            notify.notify_one();
        }
    }

    /// The running process of `key`, if any.
    pub(crate) fn running(&self, key: &ProcessKey) -> Option<Arc<AgentProcess>> {
        lock(&self.running)
            .get(key)
            .filter(|process| !process.exited.is_cancelled())
            .cloned()
    }

    /// Any initialized process of `agent` on `runtime`, for capabilities.
    pub(crate) fn running_of(&self, runtime: &str, agent: &str) -> Option<Arc<AgentProcess>> {
        lock(&self.running)
            .values()
            .find(|process| {
                process.key.runtime == runtime
                    && process.key.agent == agent
                    && process.init.get().is_some()
                    && !process.exited.is_cancelled()
            })
            .cloned()
    }

    fn by_connection(
        &self,
        client: &RuntimeClient,
        agent: &str,
        id: &Option<String>,
    ) -> Option<Arc<AgentProcess>> {
        lock(&self.running)
            .values()
            .find(|process| {
                process.key.runtime == client.runtime_id()
                    && process.key.agent == agent
                    && &process.reference.process == id
                    && process.client.epoch() == client.epoch()
            })
            .cloned()
    }

    async fn gate(&self, key: &ProcessKey) -> tokio::sync::OwnedMutexGuard<()> {
        let gate = {
            let mut gates = lock(&self.starting);
            gates.retain(|_, gate| Arc::strong_count(gate) > 1);
            Arc::clone(gates.entry(key.clone()).or_default())
        };
        gate.lock_owned().await
    }

    /// Hold an existing process without starting one just to delete a transcript.
    pub(super) async fn hold_running(
        &self,
        inner: &Arc<super::super::Inner>,
        key: &ProcessKey,
    ) -> Option<(Arc<AgentProcess>, ProcessUse)> {
        let _gate = self.gate(key).await;
        let process = self.running(key)?;
        let guard = ProcessUse::hold(&process, inner);
        Some((process, guard))
    }

    /// The process of `agent`, started and initialized when it is not
    /// running, marked in use until the returned guard drops.
    pub(crate) async fn acquire(
        &self,
        inner: &Arc<super::super::Inner>,
        agent: &RuntimeAgent,
        root: Option<SessionId>,
    ) -> Result<(Arc<AgentProcess>, ProcessUse), String> {
        self.acquire_until(inner, agent, root, &CancellationToken::new())
            .await
    }

    pub(super) async fn acquire_until(
        &self,
        inner: &Arc<super::super::Inner>,
        agent: &RuntimeAgent,
        root: Option<SessionId>,
        cancel: &CancellationToken,
    ) -> Result<(Arc<AgentProcess>, ProcessUse), String> {
        let cancelled = || "agent startup cancelled".to_owned();
        let runtime = agent.runtime.as_str();
        // A sessionless check can use any initialized process, including
        // one on a per-session runtime it could not start itself.
        if root.is_none()
            && let Some(process) = self.running_of(runtime, agent.agent.as_str())
            && let Some(acquired) = self.hold_running(inner, &process.key).await
        {
            return Ok(acquired);
        }
        let per_session = inner.runtimes.is_per_session(runtime);
        let client = cancel
            .run_until_cancelled(
                inner
                    .runtimes
                    .agent_connection(runtime, root.filter(|_| per_session)),
            )
            .await
            .ok_or_else(cancelled)??
            .0;
        let split = client.protocol_version().is_some_and(|version| {
            version
                .shared_minor(cookie_agent_protocol::RUNTIME_PROTOCOL_VERSION)
                .is_some_and(|minor| minor >= 26)
        });
        let key = ProcessKey {
            runtime: runtime.to_owned(),
            agent: agent.agent.to_string(),
            owner: root.filter(|_| per_session || split),
        };
        let _gate = cancel
            .run_until_cancelled(self.gate(&key))
            .await
            .ok_or_else(cancelled)?;
        let process = match self.running(&key) {
            Some(process) => process,
            None => match cancel
                .run_until_cancelled(self.start(client, key.clone(), split))
                .await
            {
                Some(started) => started?,
                None => {
                    // Still under the gate: only our own unfinished start
                    // can be registered here, never another run's process.
                    if let Some(pending) = self.running(&key) {
                        self.stop(&pending, &cancelled()).await;
                    }
                    return Err(cancelled());
                }
            },
        };
        let guard = ProcessUse::hold(&process, inner);
        Ok((process, guard))
    }

    async fn start(
        &self,
        client: RuntimeClient,
        key: ProcessKey,
        split: bool,
    ) -> Result<Arc<AgentProcess>, String> {
        // Name each start separately so a late message cannot reach a restart.
        let reference = AgentRef {
            agent: key.agent.clone(),
            process: (split && key.owner.is_some()).then(|| uuid::Uuid::now_v7().to_string()),
        };
        let (frames, frames_rx) = mpsc::unbounded_channel();
        let closed = CancellationToken::new();
        // A v1 agent is spoken to in its version (`super::v1`).
        let (peer, incoming) = Peer::start(Box::new(super::v1::V1Transport::new(RelayTransport {
            client: client.clone(),
            reference: reference.clone(),
            frames: frames_rx,
            closed: closed.clone(),
        })));
        // Register before start: even an immediate exit reaches this peer.
        let (barriers, barrier_queue) = mpsc::unbounded_channel();
        let pending = Arc::new(AgentProcess {
            barriers,
            barrier_queue: Mutex::new(Some(barrier_queue)),
            key: key.clone(),
            reference,
            client: client.clone(),
            peer: peer.clone(),
            frames,
            init: std::sync::OnceLock::new(),
            sessions: Mutex::default(),
            early: Mutex::default(),
            expected: Mutex::default(),
            subagents: Mutex::default(),
            bridge_sightings: Mutex::default(),
            sighted: tokio::sync::Notify::new(),
            exited: closed,
            exit_reason: Mutex::default(),
            url_completions: Default::default(),
            busy: AtomicUsize::new(0),
            used: AtomicU64::new(0),
            fork_point: std::sync::OnceLock::new(),
            fork_probe: std::sync::atomic::AtomicBool::new(false),
        });
        lock(&self.running).insert(key.clone(), Arc::clone(&pending));
        if let Err(reason) = client
            .agent_request::<_, Empty>(method::AGENT_START, &pending.reference, START_TIMEOUT)
            .await
        {
            self.stop(&pending, &reason).await;
            return Err(format!(
                "runtime `{}` could not start ACP agent `{}`: {reason}",
                key.runtime, key.agent
            ));
        }
        let initialized = tokio::time::timeout(
            START_TIMEOUT,
            peer.request::<_, wire::InitializeResponse>(
                wire::method::INITIALIZE,
                &wire::InitializeRequest {
                    protocol_version: wire::PROTOCOL_VERSION,
                    // v2 has no client file system or terminals, and
                    // notices, compaction, boolean options, plans, and
                    // subagents are every v2 client's.
                    info: serde_json::json!({
                        "name": "cookie-agent",
                        "title": "Cookie Agent",
                        "version": env!("CARGO_PKG_VERSION"),
                    }),
                    capabilities: serde_json::json!({
                        "elicitation": super::elicitation::capabilities(),
                    }),
                    // What a v1 agent reads instead, which v2 agents ignore:
                    // no file system or terminals of the client's.
                    client_info: serde_json::json!({
                        "name": "cookie-agent",
                        "title": "Cookie Agent",
                        "version": env!("CARGO_PKG_VERSION"),
                    }),
                    // The v1 forms of what v2 gives every client: notices,
                    // compaction, boolean options, and subagent sessions
                    // (their RFDs), and command output as `_meta` keys of
                    // the agent's calls (`super::v1` makes them v2's).
                    client_capabilities: serde_json::json!({
                        "fs": {"readTextFile": false, "writeTextFile": false},
                        "terminal": false,
                        "session": {
                            "notices": {},
                            "compaction": {},
                            "configOptions": {"boolean": {}},
                        },
                        "subagents": {},
                        "_meta": {"terminal_output": true},
                        "elicitation": super::elicitation::capabilities(),
                    }),
                },
            ),
        )
        .await;
        let init = match initialized {
            Ok(Ok(init)) => init,
            Ok(Err(error)) => {
                let reason = pending
                    .exit_reason()
                    .unwrap_or_else(|| agent_error_message(&error));
                self.stop(&pending, &reason).await;
                return Err(format!(
                    "ACP agent `{}` of runtime `{}` failed to initialize: {reason}",
                    key.agent, key.runtime
                ));
            }
            Err(_) => {
                self.stop(&pending, "it did not answer `initialize`").await;
                return Err(format!(
                    "ACP agent `{}` of runtime `{}` did not answer `initialize` within {} s",
                    key.agent,
                    key.runtime,
                    START_TIMEOUT.as_secs()
                ));
            }
        };
        if init.protocol_version != wire::PROTOCOL_VERSION
            && init.protocol_version != wire::V1_PROTOCOL_VERSION
        {
            let reason = format!(
                "it speaks ACP v{}; cookie needs ACP v{} or v{}",
                init.protocol_version,
                wire::PROTOCOL_VERSION,
                wire::V1_PROTOCOL_VERSION
            );
            self.stop(&pending, &reason).await;
            return Err(format!(
                "ACP agent `{}` of runtime `{}` cannot be used: {reason}",
                key.agent, key.runtime
            ));
        }
        let _ = pending.init.set(init);
        let barriers = lock(&pending.barrier_queue)
            .take()
            .expect("the dispatcher starts once");
        tokio::spawn(dispatch(Arc::downgrade(&pending), incoming, barriers));
        Ok(pending)
    }

    /// Stop an isolated process only if the caller holds all its uses.
    pub(super) async fn stop_if_unused(
        &self,
        process: &Arc<AgentProcess>,
        held: usize,
        reason: &str,
    ) {
        if process.key.owner.is_none() {
            return;
        }
        let _gate = self.gate(&process.key).await;
        if process.busy.load(Ordering::Acquire) == held {
            self.stop(process, reason).await;
        }
    }

    /// A root was unloaded or deleted. Active subagents retain their process.
    pub(crate) async fn stop_owner(&self, root: SessionId) {
        let owned = lock(&self.running)
            .values()
            .filter(|p| p.key.owner == Some(root))
            .cloned()
            .collect::<Vec<_>>();
        for process in owned {
            self.stop_if_unused(&process, 0, "session closed").await;
        }
    }

    /// Stops `process` for `reason`: it is gone at once, and the runtime is
    /// asked to stop it.
    pub(crate) async fn stop(&self, process: &Arc<AgentProcess>, reason: &str) {
        {
            let mut running = lock(&self.running);
            if running
                .get(&process.key)
                .is_some_and(|current| Arc::ptr_eq(current, process))
            {
                running.remove(&process.key);
            } else {
                return;
            }
        }
        process.gone(format!("the agent's process was stopped ({reason})"));
        self.forget_sessions_of(process);
        let _ = process
            .client
            .agent_request::<_, Empty>(
                method::AGENT_STOP,
                &process.reference,
                Duration::from_secs(10),
            )
            .await;
    }

    /// Stops every process, as the engine shuts down.
    pub(crate) async fn stop_all(&self) {
        let running = lock(&self.running).drain().collect::<Vec<_>>();
        for (_, process) in running {
            process.gone("the daemon is shutting down".to_owned());
            let _ = process
                .client
                .agent_request::<_, Empty>(
                    method::AGENT_STOP,
                    &process.reference,
                    Duration::from_secs(3),
                )
                .await;
        }
    }

    fn exited(&self, client: &RuntimeClient, agent: &str, id: &Option<String>, reason: String) {
        let Some(process) = self.by_connection(client, agent, id) else {
            return;
        };
        // A stop may have removed it and a new start reused the key.
        if let std::collections::hash_map::Entry::Occupied(entry) =
            lock(&self.running).entry(process.key.clone())
            && Arc::ptr_eq(entry.get(), &process)
        {
            entry.remove();
        }
        process.gone(reason);
        self.forget_sessions_of(&process);
    }

    /// Drops the ACP sessions of `process`, which is gone, and the bridges
    /// bound to them: a later turn of one of those cookie sessions resumes
    /// its ACP session in a new process, over a new bridge.
    fn forget_sessions_of(&self, process: &Arc<AgentProcess>) {
        let mut bridges = Vec::new();
        lock(&self.sessions).retain(|_, live| {
            if !Arc::ptr_eq(&live.process, process) {
                return true;
            }
            if let Some(bridge) = &live.bridge {
                bridges.push(super::mcp::bridge_key(&process.client, bridge));
            }
            false
        });
        let mut bound = lock(&self.bridges);
        for bridge in bridges {
            bound.remove(&bridge);
        }
    }

    fn connection_lost(&self, client: &RuntimeClient) {
        let lost = {
            let mut running = lock(&self.running);
            let keys = running
                .iter()
                .filter(|(_, process)| {
                    process.client.runtime_id() == client.runtime_id()
                        && process.client.epoch() == client.epoch()
                })
                .map(|(key, _)| key.clone())
                .collect::<Vec<_>>();
            keys.into_iter()
                .filter_map(|key| running.remove(&key))
                .collect::<Vec<_>>()
        };
        for process in lost {
            process.gone(format!(
                "the connection to runtime `{}` ended",
                client.runtime_id()
            ));
            self.forget_sessions_of(&process);
        }
    }
}

/// The message of an error an agent answered, or why there was no answer.
pub(crate) fn agent_error_message(error: &RpcError) -> String {
    match error {
        RpcError::Remote { message, data, .. } => match data
            .as_ref()
            .and_then(|data| data.get("message").or_else(|| data.get("details")))
            .and_then(Value::as_str)
        {
            Some(detail) if !detail.is_empty() && detail != message => {
                format!("{message}: {detail}")
            }
            _ => message.clone(),
        },
        other => other.to_string(),
    }
}

/// Routes what the agent sends: updates and permission requests to their
/// session, other requests refused.
async fn dispatch(
    process: Weak<AgentProcess>,
    mut incoming: mpsc::Receiver<Incoming>,
    mut barriers: mpsc::UnboundedReceiver<tokio::sync::oneshot::Sender<()>>,
) {
    loop {
        // Messages first: a barrier is answered only once every message
        // that arrived before it is routed.
        let message = tokio::select! {
            biased;
            message = incoming.recv() => match message {
                Some(message) => message,
                None => return,
            },
            barrier = barriers.recv() => {
                if let Some(barrier) = barrier {
                    let _ = barrier.send(());
                }
                continue;
            }
        };
        let Some(process) = process.upgrade() else {
            return;
        };
        match message {
            Incoming::Notification(notification) => {
                if super::elicitation::completed(&process, &notification)
                    || notification.method != wire::method::SESSION_UPDATE
                {
                    continue;
                }
                if let Ok(update) = notification.params::<wire::SessionNotification>() {
                    // A subagent announced: its requests may come before
                    // cookie has routed its session.
                    if update.update.get("sessionUpdate").and_then(Value::as_str)
                        == Some("subagent_update")
                        && let Some(child) = update.update.get("sessionId").and_then(Value::as_str)
                        && !lock(&process.sessions).contains_key(child)
                    {
                        lock(&process.expected).insert(child.to_owned());
                    }
                    // Sighted once routed: a bridge call it names reaches the
                    // session's runner after it.
                    let sighting = super::mcp::sighting_of(&update.update);
                    let _ =
                        process.deliver(&update.session_id, SessionEvent::Update(update.update));
                    if let Some(sighting) = sighting {
                        super::mcp::sight(&process, &update.session_id, sighting);
                    }
                }
            }
            Incoming::Request(request) => {
                let Some(request) = super::elicitation::route(&process, request) else {
                    continue;
                };
                if request.method != wire::method::SESSION_REQUEST_PERMISSION {
                    let method = request.method.clone();
                    tokio::spawn(async move {
                        let _ = request
                            .fail(RpcError::remote(
                                -32601,
                                format!("cookie does not offer `{method}`"),
                            ))
                            .await;
                    });
                    continue;
                }
                let params = match request.params::<wire::PermissionRequest>() {
                    Ok(params) => params,
                    Err(error) => {
                        tokio::spawn(async move {
                            let _ = request.fail(error).await;
                        });
                        continue;
                    }
                };
                let session = params.session_id.clone();
                if let Err(SessionEvent::Permission(_, request)) = process.deliver(
                    &session,
                    SessionEvent::Permission(Box::new(params), request),
                ) {
                    // No turn of the session runs: nothing can answer.
                    tokio::spawn(async move {
                        let _ = request.respond(&wire::permission_outcome(None)).await;
                    });
                }
            }
        }
    }
}

/// An agent's ACP messages over its runtime connection.
struct RelayTransport {
    client: RuntimeClient,
    reference: AgentRef,
    frames: mpsc::UnboundedReceiver<Value>,
    closed: CancellationToken,
}

#[async_trait]
impl Transport for RelayTransport {
    async fn send(&mut self, frame: MessageFrame) -> Result<(), TransportError> {
        let message = match frame {
            MessageFrame::Value(value) => value,
            MessageFrame::Text(text) => serde_json::from_str(&text)?,
            MessageFrame::Bytes(bytes) => serde_json::from_slice(&bytes)?,
        };
        self.client
            .agent_notify(
                method::AGENT_MESSAGE,
                &AgentMessageParams {
                    agent: self.reference.agent.clone(),
                    process: self.reference.process.clone(),
                    message,
                },
            )
            .await
            .map_err(TransportError::Other)
    }

    async fn recv(&mut self) -> Result<Option<MessageFrame>, TransportError> {
        tokio::select! {
            () = self.closed.cancelled() => Ok(None),
            frame = self.frames.recv() => Ok(frame.map(MessageFrame::Value)),
        }
    }
}

/// What the engine does with the runtimes' `agent/*` notifications.
pub(crate) struct RelayHandler {
    inner: Weak<super::super::Inner>,
}

impl RelayHandler {
    pub(crate) fn new(inner: Weak<super::super::Inner>) -> Self {
        Self { inner }
    }
}

impl crate::runtimes::AcpRelayHandler for RelayHandler {
    fn message(&self, client: &RuntimeClient, params: AgentMessageParams) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        if let Some(process) =
            inner
                .acp
                .processes
                .by_connection(client, &params.agent, &params.process)
        {
            let _ = process.frames.send(params.message);
        }
    }

    fn exited(&self, client: &RuntimeClient, params: AgentExitedParams) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let mut reason = match (params.status, params.message) {
            (Some(status), _) => format!("the agent's process exited with status {status}"),
            (None, Some(message)) => format!("the agent's process ended: {message}"),
            (None, None) => "the agent's process ended".to_owned(),
        };
        if !params.stderr.is_empty() {
            reason.push_str("; stderr:\n");
            reason.push_str(&params.stderr);
        }
        inner
            .acp
            .processes
            .exited(client, &params.agent, &params.process, reason);
    }

    fn mcp(&self, client: &RuntimeClient, params: AgentMcpParams) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        super::mcp::message(super::super::Engine { inner }, client.clone(), params);
    }

    fn mcp_closed(&self, client: &RuntimeClient, params: AgentMcpClosedParams) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        super::mcp::connection_closed(&inner, client, &params);
    }

    fn connection_lost(&self, client: &RuntimeClient) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        inner.acp.processes.connection_lost(client);
    }
}
