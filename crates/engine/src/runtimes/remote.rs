//! The daemon's end of the runtime protocol: runtimes that run in another
//! task or process and are reached over a frame transport.
//!
//! A [`ProtocolTemplate`] connects its runtime with its
//! [`RuntimeConnector`] and sends `runtime/initialize`, once: the
//! [`RuntimeClient`] it gets back keeps the connection, and every capability
//! instance opens over it (`capability/open`). Each instance's
//! [`RemoteToolProvider`] publishes the tools the runtime declared for it and
//! proxies preparation and execution, it routes `tool/progress`
//! into the call's capture, and it hands `tool/detachable` to the call's
//! detach point. When the connection is lost, calls in flight, backgrounded
//! ones included, fail with `runtime_unavailable`.
//! The client also keeps what the runtime reports about the MCP servers it
//! hosts (`mcp/changed` per instance, `runtime/mcp_changed` for the runtime's
//! configured servers), forwards their changes and failures to the
//! [`McpHub`], and asks the runtime to reconnect them (`mcp/reconnect`,
//! `runtime/mcp_reconnect`). The tools of its runtime-scoped servers are the
//! runtime's own (`runtime/tools_changed`): every instance of the runtime
//! carries one [`RemoteToolProvider`] for them, which a session composes
//! once per runtime.
//!
//! A runtime in a child process plugs in as another [`RuntimeConnector`]
//! (`super::process`).

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use base64::Engine as _;
use cookie_agent_config::{McpServerConfig, SkillDiscovery, SkillRegistry};
use cookie_agent_protocol::{
    CapabilityName, PreparedPresentation, ProducerDiscardParams, ProducerRegisterParams,
    ProducerSendParams, ProducerSourceStatus, ProducerUnregisterParams, RecoveryCompleteParams,
    RecoveryOutcome, RuntimeCapabilityInfo, SessionId, ToolCallId, errors,
};
use cookie_agent_runtime_api::{
    DetachPoint, DiagnosticTail, PreparedDeclaration, PreparedExecutor, PreparedSerializationKey,
    PreparedTool, ProgressSink, PromptSection, RuntimeConnection, RuntimeConnector, RuntimeInfo,
    SessionToolContext, ToolArtifacts, ToolCall, ToolCompletion, ToolError, ToolExecutionContext,
    ToolPreparationContext, ToolProvider, ToolSpec, WorkspaceContext,
    context::AgentMdContext,
    protocol::{
        self, CapabilityOpenParams, CapabilityOpenResult, CapabilityToolsChangedParams,
        ContextParams, ContextResult, DetachableParams, Empty, ExecuteOutcome, ExecuteParams,
        ExecuteResult, InitializeParams, InitializeResult, InlineMedia, McpChangedParams,
        McpReconnectParams, McpServerReport, McpServerScope, Outcome, OutcomeExt as _,
        PrepareOutcome, PrepareParams, PrepareResult, PreparedCall, PreparedRef,
        RuntimeMcpChangedParams, RuntimeMcpReconnectParams, RuntimeSettings, RuntimeSkills,
        RuntimeTools, ToolDeclarationExt as _, ToolProgressParams, ToolResultExt as _,
        WireToolCall, method,
    },
    rpc::{Incoming, IncomingNotification, IncomingRequest, Peer, RpcError},
};
use tokio::sync::Notify;

use super::{
    McpHub, McpServerFailure,
    process::ProcessConnector,
    registry::{RuntimeListingState, RuntimeRegistry, RuntimeTemplate, StartError, StartedRuntime},
};
use crate::EngineError;

/// Failed preparations whose presentation the engine has not asked for yet.
const MAX_PENDING_PRESENTATIONS: usize = 256;

/// How long the daemon waits for a runtime to answer `tool/prepare`,
/// `tool/revalidate`, or `runtime/context`. A runtime that does not is
/// taken for unavailable, and its connection is checked at once.
pub(crate) const REQUEST_DEADLINE: Duration = Duration::from_secs(30);

/// How long the daemon waits for a runtime to answer `mcp/reconnect`,
/// which may wait for a server to start or for a user to sign in to it.
pub(crate) const MCP_RECONNECT_DEADLINE: Duration = Duration::from_secs(6 * 60);

/// A runtime that speaks the runtime protocol: one connection, which every
/// capability instance of the runtime shares.
pub(crate) struct ProtocolTemplate {
    runtime_id: String,
    /// The workspace a `coding` instance gets when a session names none,
    /// such as the daemon's working directory for `local`.
    default_workspace: Option<PathBuf>,
    connector: Arc<dyn RuntimeConnector>,
    /// What the next connection initializes with, and what a live one was
    /// last sent.
    settings: Mutex<RuntimeSettings>,
    /// Bound on connecting and initializing, and on opening an instance;
    /// `None` for an in-process runtime.
    startup_timeout: Option<Duration>,
    /// How long a stopping runtime gets to answer `runtime/shutdown`.
    shutdown_grace: Duration,
    /// How the connection's liveness is checked; `None` for an in-process
    /// runtime, whose connection cannot die on its own.
    liveness: Option<super::Liveness>,
    /// Where the MCP servers instances host report to.
    mcp_hub: Option<Arc<McpHub>>,
    lifetime: cookie_agent_protocol::RuntimeLifetime,
    /// Serializes connecting, so concurrent instances share one connection.
    connecting: tokio::sync::Mutex<()>,
    /// The current connection and what it reported.
    connection: Mutex<Option<RuntimeClient>>,
    /// What the runtime offered when it last connected.
    offered: Mutex<RuntimeListingState>,
    /// Counts [`RuntimeTemplate::disconnect`]s, so a connection that
    /// finishes initializing after one is shut down instead of kept.
    disconnects: std::sync::atomic::AtomicU64,
    /// Whether listings leave out the machine the runtime reports, so the
    /// daemon places it on a machine of its own: a temporary runtime's
    /// every process is a new container or sandbox
    /// (`docs/site/specs/temporary-runtimes.md` section 6).
    own_machine: bool,
    /// How long the process runs with nothing using it before the daemon
    /// stops it; `None` keeps it running.
    idle_stop_after: Option<Duration>,
}

/// How long the daemon waits for the in-process `local` runtime to answer
/// `runtime/shutdown`.
pub(crate) const LOCAL_SHUTDOWN_GRACE: Duration = Duration::from_secs(3);

impl ProtocolTemplate {
    /// A configured template: its runtime runs `connector` and must answer
    /// `runtime/initialize`, and each `capability/open`, within
    /// `startup_timeout`.
    pub(crate) fn new(
        runtime_id: &str,
        connector: Arc<dyn RuntimeConnector>,
        settings: RuntimeSettings,
        startup_timeout: Duration,
        shutdown_grace: Duration,
    ) -> Self {
        Self {
            runtime_id: runtime_id.to_owned(),
            default_workspace: None,
            connector,
            settings: Mutex::new(settings),
            startup_timeout: Some(startup_timeout),
            shutdown_grace,
            liveness: Some(super::Liveness::DEFAULT),
            mcp_hub: None,
            lifetime: cookie_agent_protocol::RuntimeLifetime::Spawned,
            connecting: tokio::sync::Mutex::new(()),
            connection: Mutex::new(None),
            offered: Mutex::default(),
            disconnects: std::sync::atomic::AtomicU64::new(0),
            own_machine: false,
            idle_stop_after: None,
        }
    }

    /// The daemon stops the process after `after` with nothing using it.
    pub(crate) const fn with_idle_stop(mut self, after: Option<Duration>) -> Self {
        self.idle_stop_after = after;
        self
    }

    /// Listings leave out the machine the runtime reports; see
    /// [`Self::own_machine`].
    pub(crate) const fn with_own_machine(mut self) -> Self {
        self.own_machine = true;
        self
    }

    /// Reports the MCP servers its instances host to `hub`.
    pub(crate) fn with_mcp_hub(mut self, hub: Arc<McpHub>) -> Self {
        self.mcp_hub = Some(hub);
        self
    }

    /// The `local` coding runtime, whose instances open in `workspace` when
    /// a session names none.
    pub(crate) fn local(
        connector: Arc<dyn RuntimeConnector>,
        workspace: &Path,
        settings: RuntimeSettings,
    ) -> Self {
        Self {
            default_workspace: Some(workspace.to_owned()),
            startup_timeout: None,
            shutdown_grace: LOCAL_SHUTDOWN_GRACE,
            liveness: None,
            lifetime: cookie_agent_protocol::RuntimeLifetime::Builtin,
            ..Self::new(
                cookie_agent_protocol::RuntimeId::LOCAL,
                connector,
                settings,
                Duration::ZERO,
                LOCAL_SHUTDOWN_GRACE,
            )
        }
    }

    /// The runtime's live connection, connecting and initializing it when
    /// there is none, it ended, or it no longer answers (a hung `ssh`, say:
    /// checking it ends it).
    async fn connected(&self) -> Result<RuntimeClient, String> {
        let current = || {
            lock(&self.connection)
                .clone()
                .filter(|client| !client.is_closed())
        };
        if let Some(client) = current()
            && client.verify_live().await.is_ok()
        {
            return Ok(client);
        }
        let _connecting = self.connecting.lock().await;
        if let Some(client) = current() {
            return Ok(client);
        }
        let disconnects = self.disconnects.load(std::sync::atomic::Ordering::SeqCst);
        let diagnostics = Mutex::new(None);
        let settings = lock(&self.settings).clone();
        let attempt = async {
            let connection = self.connector.connect().await?;
            lock(&diagnostics).clone_from(&connection.diagnostics);
            RuntimeClient::initialize(
                connection,
                &self.runtime_id,
                &settings,
                self.shutdown_grace,
                self.mcp_hub.clone(),
            )
            .await
        };
        let result = match self.startup_timeout {
            Some(timeout) => tokio::time::timeout(timeout, attempt)
                .await
                .unwrap_or_else(|_| {
                    Err(format!(
                        "the runtime did not start within {} ms",
                        timeout.as_millis()
                    ))
                }),
            None => attempt.await,
        };
        let (client, result) = result
            .map_err(|reason| match lock(&diagnostics).as_ref() {
                Some(tail) => tail.annotate(&reason),
                None => reason,
            })
            .inspect_err(|reason| lock(&self.offered).message = Some(reason.clone()))?;
        let listing = RuntimeListingState {
            connected: true,
            capabilities: client.capabilities(),
            browse: client.browse(),
            filesystem: client.filesystem(),
            platform: result.platform,
            machine: result
                .machine
                .filter(cookie_agent_protocol::runtime_protocol::RuntimeMachine::is_valid),
            home: client.home(),
            message: None,
        };
        {
            // A disconnect counts itself under the connection lock: either it
            // finds this connection installed and takes it, or this one is
            // not installed.
            let mut connection = lock(&self.connection);
            if self.disconnects.load(std::sync::atomic::Ordering::SeqCst) != disconnects {
                drop(connection);
                let stale = client.clone();
                tokio::spawn(async move { stale.shutdown().await });
                return Err(format!(
                    "runtime `{}` was disconnected while it connected",
                    self.runtime_id
                ));
            }
            *lock(&self.offered) = listing;
            *connection = Some(client.clone());
        }
        if let Some(liveness) = self.liveness {
            client.keep_alive(liveness);
        }
        // Settings that changed while the runtime initialized reach it now.
        let latest = lock(&self.settings).clone();
        if latest != settings {
            client.update_settings(&latest);
        }
        Ok(client)
    }
}

#[async_trait]
impl RuntimeTemplate for ProtocolTemplate {
    fn runtime_id(&self) -> &str {
        &self.runtime_id
    }

    fn lifetime(&self) -> cookie_agent_protocol::RuntimeLifetime {
        self.lifetime
    }

    async fn capabilities(&self) -> Result<Vec<RuntimeCapabilityInfo>, String> {
        Ok(self.connected().await?.capabilities())
    }

    fn listing(&self) -> RuntimeListingState {
        let mut listing = lock(&self.offered).clone();
        listing.connected = lock(&self.connection)
            .as_ref()
            .is_some_and(|client| !client.is_closed());
        if listing.connected {
            listing.message = None;
        }
        if self.own_machine {
            listing.machine = None;
        }
        listing
    }

    fn default_workspace(&self, capability: &CapabilityName) -> Option<PathBuf> {
        (capability.as_str() == CapabilityName::CODING)
            .then(|| self.default_workspace.clone())
            .flatten()
    }

    async fn start(
        &self,
        capability: &CapabilityName,
        workspace: Option<&Path>,
    ) -> Result<StartedRuntime, StartError> {
        let client = self.connected().await.map_err(StartError::Connect)?;
        let open = client.open(capability, workspace);
        // A runtime that answered gave its reason; otherwise what it last
        // wrote outside the protocol may say why.
        let result = match self.startup_timeout {
            Some(timeout) => match tokio::time::timeout(timeout, open).await {
                Ok(result) => result,
                Err(_) => {
                    client.suspect();
                    return Err(StartError::Open(client.inner.annotate(&format!(
                        "the runtime did not open `{capability}` within {} ms",
                        timeout.as_millis()
                    ))));
                }
            },
            None => open.await,
        };
        result.map_err(|error| match error {
            StartError::Connect(reason) => StartError::Connect(client.inner.annotate(&reason)),
            refused @ StartError::Open(_) => refused,
        })
    }

    fn disconnect(&self) -> Vec<super::registry::RuntimeLink> {
        let mut connection = lock(&self.connection);
        self.disconnects
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        connection
            .take()
            .map(super::registry::RuntimeLink)
            .into_iter()
            .collect()
    }

    fn update_settings(&self, settings: &RuntimeSettings) {
        {
            let mut current = lock(&self.settings);
            if *current == *settings {
                return;
            }
            current.clone_from(settings);
        }
        if let Some(client) = live(&self.connection) {
            client.update_settings(settings);
        }
    }

    fn runtime_mcp_servers(&self) -> Vec<cookie_agent_protocol::McpServerInfo> {
        live(&self.connection)
            .map(|client| client.runtime_mcp_servers())
            .unwrap_or_default()
    }

    fn shell_environment(&self) -> Option<super::registry::RuntimeShellEnvironment> {
        live(&self.connection).map(|client| client.shell_environment())
    }

    fn refresh_shell_environment(&self) {
        if let Some(client) = live(&self.connection) {
            client.refresh_shell_environment();
        }
    }

    async fn reconnect_runtime_mcp(&self, server: &str) -> Result<(), EngineError> {
        match live(&self.connection) {
            Some(client) => client.reconnect_runtime_mcp(server).await,
            None => Err(EngineError::Mcp(format!(
                "runtime `{}` is not running",
                self.runtime_id
            ))),
        }
    }

    /// The daemon starts the runtime on demand, so its agents are
    /// available whether it is connected or not; until it connects they
    /// are the ones its configuration declares.
    fn acp_agents(&self) -> super::registry::RuntimeAcpAgents {
        let agents = match live(&self.connection) {
            Some(client) => client.acp_agents(),
            None => lock(&self.settings)
                .acp_agents
                .iter()
                .map(protocol::AcpAgentReport::from)
                .collect(),
        };
        super::registry::RuntimeAcpAgents {
            agents,
            available: true,
        }
    }

    async fn agent_connection(&self) -> Result<super::registry::RuntimeLink, String> {
        self.connected().await.map(super::registry::RuntimeLink)
    }

    fn idle_stop_after(&self) -> Option<Duration> {
        self.idle_stop_after
    }
}

/// The connection in `slot`, while it is open.
pub(crate) fn live(slot: &Mutex<Option<RuntimeClient>>) -> Option<RuntimeClient> {
    lock(slot).clone().filter(|client| !client.is_closed())
}

/// The settings instances of `runtime_id` get from the daemon's
/// configuration, its template's MCP servers included.
pub(crate) fn runtime_settings(
    config: &cookie_agent_config::LoadedConfiguration,
    runtime_id: &str,
) -> RuntimeSettings {
    let limits = crate::preview::PreviewLimits::from(&config.runtime.tool_output);
    RuntimeSettings {
        tool_output: protocol::ToolOutputLimits {
            max_lines: limits.max_lines as u64,
            max_bytes: limits.max_bytes as u64,
            head_lines: limits.head_lines as u64,
            tail_lines: limits.tail_lines as u64,
        },
        agent_md: protocol::AgentMdLimits {
            max_bytes: cookie_agent_runtime_api::context::AGENT_MD_MAX_BYTES,
        },
        mcp_servers: config
            .runtimes
            .iter()
            .find(|(id, _)| id.as_str() == runtime_id)
            .map(|(_, template)| {
                template
                    .mcp_servers
                    .iter()
                    .map(|(name, server)| protocol::McpServerSettings {
                        name: name.clone(),
                        config: serde_json::to_value(server)
                            .expect("MCP server configuration serializes"),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        acp_agents: acp_agent_settings(config, runtime_id),
        shell_environment: Some(config.shell_environment(runtime_id).settings()),
        processes: Some(config.processes(runtime_id).settings()),
    }
}

/// The ACP agents runtime `runtime_id` offers, as `runtime/initialize`
/// carries them: those `[acp.agents]` declares for every runtime, each
/// replaced by `[runtimes.<runtime_id>.acp.agents]`'s of the same key, and
/// that table's others. `global` offers none.
pub(crate) fn acp_agent_settings(
    config: &cookie_agent_config::LoadedConfiguration,
    runtime_id: &str,
) -> Vec<protocol::AcpAgentSettings> {
    if runtime_id == cookie_agent_protocol::RuntimeId::GLOBAL {
        return Vec::new();
    }
    let mut agents = config.runtime.acp.agents.clone();
    if let Some((_, template)) = config
        .runtimes
        .iter()
        .find(|(id, _)| id.as_str() == runtime_id)
    {
        agents.extend(template.acp_agents.clone());
    }
    agents
        .into_iter()
        .map(|(id, agent)| protocol::AcpAgentSettings {
            id: id.to_string(),
            command: agent.command,
            env: agent.env,
            description: agent.description,
            enabled: agent.enabled,
        })
        .collect()
}

/// Registers a protocol template per configured `[runtimes.<id>]` other
/// than `local`, each starting its instances with a [`ProcessConnector`].
///
/// A temporary template's processes are recorded in `records`, and those a
/// daemon before this one left running get their `stop_command` now
/// (`docs/site/specs/temporary-runtimes.md` section 5).
pub(crate) fn register_configured_templates(
    registry: &RuntimeRegistry,
    config: &cookie_agent_config::LoadedConfiguration,
    mcp_hub: &Arc<McpHub>,
    records: &Arc<super::ProcessRecords>,
) -> Result<(), EngineError> {
    let started = config
        .runtimes
        .iter()
        .filter(|(runtime_id, template)| !runtime_id.is_reserved() && template.daemon_starts())
        .map(|(runtime_id, template)| (runtime_id.as_str().to_owned(), template.clone()))
        .collect::<BTreeMap<_, _>>();
    super::temporary::recover(records, &started);
    for (runtime_id, template) in &config.runtimes {
        // A table without a command holds a dial-in runtime's settings.
        if runtime_id.is_reserved() || !template.daemon_starts() {
            continue;
        }
        let settings = runtime_settings(config, runtime_id.as_str());
        if template.scope == cookie_agent_config::RuntimeScope::Session {
            registry.register_template(Arc::new(super::PerSessionTemplate::new(
                runtime_id.as_str(),
                template.clone(),
                settings,
                Arc::clone(mcp_hub),
                Arc::clone(records),
            )))?;
            continue;
        }
        let launch = template.launch(None);
        let connector =
            ProcessConnector::new(launch.command, launch.env, template.shutdown_grace());
        let connector = if template.is_temporary() {
            connector.with_lifecycle(Arc::new(super::temporary::TemporaryProcess::new(
                runtime_id.as_str(),
                None,
                template.clone(),
                Arc::clone(records),
            )))
        } else {
            connector
        };
        let protocol = ProtocolTemplate::new(
            runtime_id.as_str(),
            Arc::new(connector),
            settings,
            template.startup_timeout(),
            template.shutdown_grace(),
        )
        .with_mcp_hub(Arc::clone(mcp_hub));
        let protocol = if template.is_temporary() {
            protocol
                .with_own_machine()
                .with_idle_stop(template.idle_stop_after)
        } else {
            protocol
        };
        registry.register_template(Arc::new(protocol))?;
    }
    Ok(())
}

/// What a plugin connection handles beyond the runtime protocol.
pub(crate) trait ClientExtension: Send + Sync {
    /// A notification the runtime protocol does not define, such as
    /// `plugin/emit`.
    fn notification(&self, client: RuntimeClient, notification: IncomingNotification);

    /// Something the daemon could not do with a message the plugin sent.
    fn diagnostic(&self, message: String);
}

/// Distinguishes every runtime connection of this process from every other,
/// so a producer registration made over one never passes for another's.
static NEXT_CONNECTION_EPOCH: AtomicU64 = AtomicU64::new(1);

/// One producer request a runtime sent: which connection, which method, and
/// its params as sent.
pub(crate) struct RuntimeProducerCall {
    /// The connection's producer source: `runtime:<runtime ID>` or
    /// `plugin:<name>`.
    pub(crate) source: cookie_agent_protocol::ProducerSource,
    pub(crate) epoch: u64,
    pub(crate) method: String,
    pub(crate) params: serde_json::Value,
}

/// The answer to a [`RuntimeProducerCall`]: its result, or why it failed.
pub(crate) type RuntimeProducerAnswer =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<serde_json::Value, String>> + Send>>;

/// Where a runtime connection's producer requests go: the engine, once it
/// opened producer messaging on the connection.
pub(crate) struct RuntimeProducerHost {
    /// Answers one producer operation.
    pub(crate) call: Box<dyn Fn(RuntimeProducerCall) -> RuntimeProducerAnswer + Send + Sync>,
    /// A connection's recovery state changed.
    pub(crate) changed: Box<dyn Fn() + Send + Sync>,
}

/// A connection's producer messaging.
#[derive(Default)]
struct ProducerState {
    /// The runtime declared `producer_messaging`.
    declared: bool,
    /// Set when the engine opens producer messaging on the connection.
    host: Option<Arc<RuntimeProducerHost>>,
    status: Option<ProducerSourceStatus>,
    outcome: Option<RecoveryOutcome>,
}

/// A plugin connection after its handshake.
/// What `plugin/initialize` tells a plugin beyond the configuration's
/// settings: where its pages are reached, and its stored settings.
#[derive(Debug, Default)]
pub(crate) struct PluginStart {
    pub(crate) ui_base_url: Option<String>,
    pub(crate) settings: Option<cookie_agent_protocol::ElicitationContent>,
}

pub(crate) struct PluginHandshake {
    pub(crate) client: RuntimeClient,
    pub(crate) result: cookie_agent_protocol::ExtensionInitializeResult,
    /// What the daemon ignored in the plugin's reply, one entry each.
    pub(crate) notes: Vec<String>,
}

/// Drops the entries of a plugin's initialize reply's `capabilities.intercept`
/// this build cannot use, before the reply is decoded: one it cannot read,
/// one naming a hook it does not dispatch, and one repeating a hook. Returns
/// a note for each (`docs/site/specs/compatibility-v1.md` section 9.1).
fn take_unusable_intercepts(reply: &mut serde_json::Value) -> Vec<String> {
    let Some(entries) = reply
        .pointer_mut("/capabilities/intercept")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return Vec::new();
    };
    let mut notes = Vec::new();
    let mut seen = std::collections::HashSet::new();
    entries.retain(|entry| {
        let intercept = match serde_json::from_value::<cookie_agent_protocol::ExtensionIntercept>(
            entry.clone(),
        ) {
            Ok(intercept) => intercept,
            Err(error) => {
                notes.push(format!(
                    "the plugin declares an intercept entry this daemon cannot read ({error}); \
                         it is skipped"
                ));
                return false;
            }
        };
        let hook = intercept.hook.as_str();
        if cookie_agent_protocol::ExtensionInterceptionHook::from_name(hook).is_none() {
            notes.push(format!(
                "the plugin intercepts hook `{hook}`, which this daemon does not know; \
                 it is skipped"
            ));
            return false;
        }
        if !seen.insert(hook.to_owned()) {
            notes.push(format!(
                "the plugin intercepts hook `{hook}` more than once; only its first entry is used"
            ));
            return false;
        }
        true
    });
    notes
}

/// Drops the patterns of a plugin's initialize reply's
/// `capabilities.subscribe_events` this build cannot read, before the reply
/// is decoded, and returns a note for each.
fn take_unreadable_event_patterns(reply: &mut serde_json::Value) -> Vec<String> {
    let Some(patterns) = reply
        .pointer_mut("/capabilities/subscribe_events")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return Vec::new();
    };
    let mut notes = Vec::new();
    patterns.retain(|pattern| {
        match serde_json::from_value::<cookie_agent_protocol::EventPattern>(pattern.clone()) {
            Ok(_) => true,
            Err(error) => {
                notes.push(format!(
                    "the plugin subscribes to events by {pattern}, which this daemon cannot read \
                     ({error}); it is skipped"
                ));
                false
            }
        }
    });
    notes
}

/// Reads a handshake reply: the peer's version first, from the raw JSON
/// (`docs/site/specs/compatibility-v1.md` section 3.2), then the rest.
fn read_handshake<T: serde::de::DeserializeOwned>(
    supported: cookie_agent_protocol::SemVer,
    reply: serde_json::Value,
) -> Result<T, String> {
    cookie_agent_protocol::negotiate_version(supported, &reply)
        .map_err(|refusal| refusal.to_string())?;
    serde_json::from_value(reply).map_err(|error| format!("invalid reply: {error}"))
}

/// One connection to a runtime. Dropping the last handle closes it.
#[derive(Clone)]
pub(crate) struct RuntimeClient {
    inner: Arc<ClientInner>,
}

/// One capability instance of a runtime: its connection, shared with the
/// runtime's other instances, and its handle on that connection.
#[derive(Clone)]
pub(crate) struct InstanceConnection {
    pub(crate) client: RuntimeClient,
    /// `None` for a plugin, whose connection has one implicit instance.
    pub(crate) instance: Option<String>,
}

impl InstanceConnection {
    /// The instance's `AGENTS.md` context for a run of `preset`.
    pub(crate) async fn agent_md(
        &self,
        preset: Option<&str>,
    ) -> Result<Option<AgentMdContext>, EngineError> {
        match &self.instance {
            Some(instance) => self.client.agent_md(instance, preset, false).await,
            None => Ok(None),
        }
    }

    /// Requests root-only I/O when negotiated and filters legacy replies to
    /// the workspace-root file. A legacy read error still reaches the caller.
    pub(crate) async fn root_agent_md(
        &self,
        workspace: &str,
        preset: Option<&str>,
    ) -> Result<Option<AgentMdContext>, EngineError> {
        let Some(instance) = &self.instance else {
            return Ok(None);
        };
        let root_only = self
            .client
            .inner
            .protocol_version
            .get()
            .is_some_and(|version| *version >= protocol::ROOT_ONLY_CONTEXT_SINCE);
        let mut context = self
            .client
            .agent_md(instance, preset.filter(|_| !root_only), root_only)
            .await?;
        if let Some(context) = &mut context {
            context
                .entries
                .retain(|entry| entry.source.as_str() == "AGENTS.md");
            context.skipped.retain(|skip| {
                is_workspace_agent_md_path(workspace, skip.path.as_str(), root_only)
            });
            for skip in &mut context.skipped {
                skip.path = cookie_agent_protocol::SafeDisplayText::new("AGENTS.md")
                    .expect("static source");
            }
        }
        Ok(context)
    }

    /// The MCP servers the instance hosts, with their last reported status.
    pub(crate) fn mcp_servers(&self) -> Vec<HostedMcpServer> {
        self.instance
            .as_deref()
            .map(|instance| self.client.mcp_servers(instance))
            .unwrap_or_default()
    }

    /// Asks the runtime to reconnect the instance's MCP server `server` now
    /// and waits for the attempt.
    pub(crate) async fn reconnect_mcp(&self, server: &str) -> Result<(), EngineError> {
        let instance = self
            .instance
            .as_deref()
            .ok_or_else(|| EngineError::Mcp(format!("unknown MCP server `{server}`")))?;
        self.client.reconnect_mcp(instance, server).await
    }

    /// Asks the runtime to retry the instance's failed MCP servers, and
    /// the failed runtime-scoped ones it shares.
    pub(crate) fn retry_failed_mcp(&self) {
        if let Some(instance) = &self.instance {
            self.client.retry_failed_mcp(instance);
            self.client.retry_failed_runtime_mcp();
        }
    }

    /// The MCP servers some session may want of this instance: its own
    /// (workspace-scoped) ones and its runtime's runtime-scoped ones, by
    /// name; `None` unless the runtime takes servers on demand.
    pub(crate) fn mcp_candidates(&self) -> Option<(Vec<String>, Vec<String>)> {
        let instance = self.instance.as_deref()?;
        if !self.client.mcp_on_demand() {
            return None;
        }
        Some(self.client.mcp_candidates(instance))
    }

    /// Tells the runtime which servers some session wants: the instance's
    /// own, or with `runtime_scope` its runtime's; [`Self::mcp_settled`]
    /// waits for the attempts.
    pub(crate) fn want_mcp(&self, runtime_scope: bool, servers: Vec<String>) {
        let instance = if runtime_scope {
            None
        } else {
            let Some(instance) = self.instance.clone() else {
                return;
            };
            Some(instance)
        };
        self.client.want_mcp(instance, servers);
    }

    /// Waits for the MCP retries of the connection.
    pub(crate) async fn mcp_settled(&self) {
        self.client.mcp_settled().await;
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.client.epoch()
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.client.is_closed()
    }

    pub(crate) fn produces(&self) -> bool {
        self.client.produces()
    }

    pub(crate) fn producer_status(&self) -> Option<ProducerSourceStatus> {
        self.client.producer_status()
    }

    pub(crate) fn start_producers(&self, host: &Arc<RuntimeProducerHost>) -> bool {
        self.client.start_producers(host)
    }
}

struct ClientInner {
    peer: Peer,
    runtime_id: String,
    /// This connection's producer epoch; see [`NEXT_CONNECTION_EPOCH`].
    epoch: u64,
    /// The producer source of the connection, once initialized:
    /// `runtime:<runtime ID>`, or `plugin:<name>` for a plugin.
    producer_source: OnceLock<cookie_agent_protocol::ProducerSource>,
    /// Handles what the runtime protocol does not define, for a plugin.
    extension: OnceLock<Arc<dyn ClientExtension>>,
    producers: Mutex<ProducerState>,
    /// What the runtime writes outside the protocol, such as its stderr.
    diagnostics: Option<DiagnosticTail>,
    /// How long [`RuntimeClient::shutdown`] waits for the runtime.
    shutdown_grace: Duration,
    /// What the runtime offers, from its initialize reply.
    capabilities: OnceLock<Vec<RuntimeCapabilityInfo>>,
    /// The runtime's operating system, from its initialize reply.
    platform: Mutex<Option<String>>,
    /// The runtime's home directory, from its initialize reply, when it
    /// reported a valid one.
    home: Mutex<Option<String>>,
    /// Each instance's declared tools, by instance handle (`None` for a
    /// plugin's implicit instance): from its open reply or its latest
    /// `tools_changed`.
    tools: Mutex<HashMap<Option<String>, Arc<DeclaredTools>>>,
    /// Executing calls by prepared ID: where their progress and detach
    /// point reach the host.
    executions: Mutex<HashMap<u64, ExecutionHost>>,
    /// Presentations of calls that failed to prepare, by call.
    presentations: Mutex<VecDeque<(ToolCallId, PreparedPresentation)>>,
    /// The MCP servers the runtime hosts.
    mcp: Mutex<HostedMcp>,
    mcp_hub: Option<Arc<McpHub>>,
    /// `mcp/reconnect` retries in flight; a run waits for them.
    mcp_retries: AtomicUsize,
    mcp_settled: Notify,
    /// How the connection's liveness is checked, once
    /// [`RuntimeClient::keep_alive`] started watching it.
    liveness: OnceLock<super::Liveness>,
    /// Wakes the liveness watch to check a suspect connection at once.
    probe: super::liveness::Probe,
    /// The ACP agents the runtime hosts, from its initialize reply or its
    /// latest `runtime/agents_changed`.
    acp_agents: Mutex<Vec<protocol::AcpAgentReport>>,
    /// The runtime's protocol version, from its initialize reply.
    protocol_version: OnceLock<cookie_agent_protocol::SemVer>,
    /// The runtime answers transfers' `fs/*` requests, from its initialize
    /// reply.
    files: std::sync::atomic::AtomicBool,
    /// This runtime accepted HTTP streaming on this dial-in connection.
    fs_http_transfer: std::sync::atomic::AtomicBool,
    /// The runtime answers `net/*` (runtime protocol 1.19.0).
    net: std::sync::atomic::AtomicBool,
    /// The user may browse the runtime's files (runtime protocol 1.20.0).
    browse: std::sync::atomic::AtomicBool,
    /// With `browse`, the ID of the files the runtime sees.
    filesystem: OnceLock<String>,
    /// The runtime takes MCP servers on demand (runtime protocol 1.17.0):
    /// it starts none until `mcp/wanted` names it.
    mcp_on_demand: std::sync::atomic::AtomicBool,
    /// How the runtime's latest capture of the user's shell environment
    /// went, from its latest `runtime/shell_environment`.
    shell_environment: Mutex<Option<protocol::ShellEnvironmentReport>>,
}

/// The first runtime protocol whose runtimes capture the user's shell
/// environment and take `runtime/shell_environment_refresh`.
const SHELL_ENVIRONMENT_SINCE: cookie_agent_protocol::SemVer =
    cookie_agent_protocol::SemVer::new(1, 12, 0);

/// The first runtime protocol whose runtimes take
/// `runtime/settings_changed`.
const SETTINGS_CHANGED_SINCE: cookie_agent_protocol::SemVer =
    cookie_agent_protocol::SemVer::new(1, 10, 0);

/// The MCP server definitions of `settings`, by server name.
fn mcp_definitions(settings: &RuntimeSettings) -> BTreeMap<String, McpServerConfig> {
    settings
        .mcp_servers
        .iter()
        .filter_map(|server| {
            serde_json::from_value(server.config.clone())
                .ok()
                .map(|config| (server.name.clone(), config))
        })
        .collect()
}

/// What the daemon knows about the MCP servers a runtime hosts.
#[derive(Default)]
struct HostedMcp {
    /// The template's definitions, by server name.
    definitions: BTreeMap<String, McpServerConfig>,
    /// Each instance's servers, by instance handle.
    instances: BTreeMap<String, InstanceMcp>,
    /// Every server the runtime is configured with, from its initialize
    /// reply or its latest `runtime/mcp_changed`: the runtime-scoped ones
    /// live, the workspace-scoped ones as configured. Empty from a runtime
    /// older than runtime protocol 1.5.0.
    runtime: Vec<McpServerReport>,
    /// A retry of the failed runtime-scoped servers is in flight.
    runtime_retrying: bool,
}

/// The MCP servers of one instance.
#[derive(Default)]
struct InstanceMcp {
    /// The instance's workspace.
    workspace: Option<String>,
    /// Their last reported status; `None` before the open reply or the
    /// first report.
    servers: Option<Vec<McpServerReport>>,
}

/// One MCP server a runtime hosts, as `mcp.server.list` shows it.
#[derive(Clone, Debug)]
pub(crate) struct HostedMcpServer {
    pub(crate) runtime_id: String,
    pub(crate) workspace: Option<String>,
    /// Its definition in the runtime's template; `None` for a server the
    /// runtime's own machine defines (a dial-in runtime's
    /// `[runtimes.local.mcp]`), which the daemon never sees.
    pub(crate) definition: Option<McpServerConfig>,
    pub(crate) report: McpServerReport,
}

/// The runtime's own tools, outside any instance, as each instance of the
/// runtime carries them: a session composes them once per runtime, under
/// the runtime's ID.
#[derive(Clone)]
pub(crate) struct SharedTools {
    /// The runtime without a workspace, as calls to them see it.
    pub(crate) info: Arc<RuntimeInfo>,
    pub(crate) provider: Arc<dyn ToolProvider>,
}

impl Drop for ClientInner {
    fn drop(&mut self) {
        self.peer.close();
    }
}

#[derive(Default)]
struct DeclaredTools {
    specs: Vec<ToolSpec>,
    prompt_sections: Vec<PromptSection>,
    /// The group each tool names, by tool; a tool that names an undeclared
    /// or invalid group has none, and belongs to its capability's group.
    groups: std::collections::HashMap<String, cookie_agent_runtime_api::ToolGroup>,
}

impl From<RuntimeTools> for DeclaredTools {
    fn from(tools: RuntimeTools) -> Self {
        let declared = tools
            .groups
            .iter()
            .filter(|group| group.is_valid())
            .map(|group| (group.name.as_str(), group))
            .collect::<std::collections::HashMap<_, _>>();
        let groups = tools
            .tools
            .iter()
            .filter_map(|tool| {
                let group = declared.get(tool.group.as_deref()?)?;
                Some((
                    tool.name.clone(),
                    cookie_agent_runtime_api::ToolGroup {
                        name: group.name.clone().into(),
                        summary: group.summary.clone().into(),
                        deferred: group.default
                            == Some(cookie_agent_protocol::ToolGroupState::Deferred),
                    },
                ))
            })
            .collect();
        Self {
            groups,
            specs: tools
                .tools
                .into_iter()
                .map(protocol::ToolDeclaration::into_spec)
                .collect(),
            prompt_sections: tools
                .prompt_sections
                .into_iter()
                .map(PromptSection::from)
                .collect(),
        }
    }
}

struct ExecutionHost {
    progress: ProgressSink,
    detach: DetachPoint,
}

/// One `mcp/reconnect` retry in flight.
struct McpRetry(Arc<ClientInner>);

impl Drop for McpRetry {
    fn drop(&mut self) {
        if self.0.mcp_retries.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.mcp_settled.notify_waiters();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl RuntimeClient {
    /// Connects over `transport` and initializes the runtime. The error is
    /// a human-readable reason.
    pub(crate) async fn initialize(
        connection: RuntimeConnection,
        runtime_id: &str,
        settings: &RuntimeSettings,
        shutdown_grace: Duration,
        mcp_hub: Option<Arc<McpHub>>,
    ) -> Result<(Self, InitializeResult), String> {
        Self::initialize_on(
            connection,
            runtime_id,
            settings,
            shutdown_grace,
            mcp_hub,
            false,
        )
        .await
    }

    /// Initializes a runtime dialing in to the daemon's HTTP listener,
    /// which also serves the transfer relay.
    pub(super) async fn initialize_dial_in(
        connection: RuntimeConnection,
        runtime_id: &str,
        settings: &RuntimeSettings,
        shutdown_grace: Duration,
        mcp_hub: Option<Arc<McpHub>>,
    ) -> Result<(Self, InitializeResult), String> {
        Self::initialize_on(
            connection,
            runtime_id,
            settings,
            shutdown_grace,
            mcp_hub,
            true,
        )
        .await
    }

    async fn initialize_on(
        connection: RuntimeConnection,
        runtime_id: &str,
        settings: &RuntimeSettings,
        shutdown_grace: Duration,
        mcp_hub: Option<Arc<McpHub>>,
        offer_http_transfer: bool,
    ) -> Result<(Self, InitializeResult), String> {
        let (peer, incoming) = Peer::start(connection.transport);
        let definitions = mcp_definitions(settings);
        let inner = Arc::new(ClientInner {
            peer,
            runtime_id: runtime_id.to_owned(),
            epoch: NEXT_CONNECTION_EPOCH.fetch_add(1, Ordering::Relaxed),
            producer_source: OnceLock::new(),
            extension: OnceLock::new(),
            producers: Mutex::default(),
            diagnostics: connection.diagnostics,
            shutdown_grace,
            capabilities: OnceLock::new(),
            platform: Mutex::default(),
            home: Mutex::default(),
            tools: Mutex::default(),
            executions: Mutex::default(),
            presentations: Mutex::default(),
            mcp: Mutex::new(HostedMcp {
                definitions,
                ..HostedMcp::default()
            }),
            mcp_hub,
            mcp_retries: AtomicUsize::new(0),
            mcp_settled: Notify::new(),
            liveness: OnceLock::new(),
            probe: super::liveness::Probe::default(),
            acp_agents: Mutex::default(),
            protocol_version: OnceLock::new(),
            files: std::sync::atomic::AtomicBool::new(false),
            fs_http_transfer: std::sync::atomic::AtomicBool::new(false),
            net: std::sync::atomic::AtomicBool::new(false),
            browse: std::sync::atomic::AtomicBool::new(false),
            filesystem: OnceLock::new(),
            mcp_on_demand: std::sync::atomic::AtomicBool::new(false),
            shell_environment: Mutex::default(),
        });
        tokio::spawn(handle_incoming(Arc::downgrade(&inner), incoming));
        let mut features = vec![protocol::MCP_ON_DEMAND.to_owned()];
        if offer_http_transfer {
            features.push(protocol::FS_HTTP_TRANSFER.to_owned());
        }
        let reply: serde_json::Value = inner
            .peer
            .request(
                method::INITIALIZE,
                &InitializeParams {
                    protocol_version: cookie_agent_protocol::RUNTIME_PROTOCOL_VERSION,
                    engine_version: env!("CARGO_PKG_VERSION").to_owned(),
                    features,
                    runtime_id: runtime_id.to_owned(),
                    settings: settings.clone(),
                },
            )
            .await
            .map_err(|error| format!("runtime `{runtime_id}`: {error}"))?;
        let result: InitializeResult =
            read_handshake(cookie_agent_protocol::RUNTIME_PROTOCOL_VERSION, reply)
                .map_err(|reason| format!("runtime `{runtime_id}`: {reason}"))?;
        let _ = inner.protocol_version.set(result.protocol_version);
        let shared_minor = result
            .protocol_version
            .shared_minor(cookie_agent_protocol::RUNTIME_PROTOCOL_VERSION);
        inner
            .files
            .store(result.files, std::sync::atomic::Ordering::Release);
        inner
            .net
            .store(result.net, std::sync::atomic::Ordering::Release);
        inner
            .browse
            .store(result.browse, std::sync::atomic::Ordering::Release);
        if let Some(filesystem) = result.filesystem.clone().filter(|id| valid_filesystem(id)) {
            let _ = inner.filesystem.set(filesystem);
        }
        for feature in &result.features {
            if feature == protocol::MCP_ON_DEMAND {
                inner
                    .mcp_on_demand
                    .store(true, std::sync::atomic::Ordering::Release);
                continue;
            }
            if feature == protocol::FS_HTTP_TRANSFER {
                let supported = offer_http_transfer
                    && result.files
                    && shared_minor
                        .is_some_and(|minor| minor >= protocol::FS_HTTP_TRANSFER_SINCE.minor());
                inner.fs_http_transfer.store(supported, Ordering::Release);
                continue;
            }
            eprintln!(
                "cookie-agent: runtime `{runtime_id}` declares feature `{feature}`, which this \
                 daemon does not know; ignoring it"
            );
        }
        if let Ok(source) = cookie_agent_protocol::ProducerSource::runtime(runtime_id) {
            let _ = inner.producer_source.set(source);
        }
        lock(&inner.producers).declared = result.producer_messaging;
        let mut capabilities = Vec::with_capacity(result.capabilities.len());
        for declared in &result.capabilities {
            if capabilities
                .iter()
                .any(|known: &RuntimeCapabilityInfo| known.name == declared.name)
            {
                return Err(format!(
                    "the runtime offers capability `{}` twice",
                    declared.name
                ));
            }
            capabilities.push(RuntimeCapabilityInfo {
                name: declared.name.clone(),
                kind: declared.kind.clone(),
                takes_workspace: declared.takes_workspace,
                description: declared.description.clone(),
            });
        }
        let _ = inner.capabilities.set(capabilities);
        lock(&inner.platform).clone_from(&result.platform);
        *lock(&inner.home) = result
            .home
            .clone()
            .filter(|home| cookie_agent_protocol::runtime_protocol::is_valid_home(home));
        if !result.mcp_servers.is_empty() {
            {
                let mut mcp = lock(&inner.mcp);
                // A report sent after the reply may already be here; it is
                // newer.
                if mcp.runtime.is_empty() {
                    mcp.runtime.clone_from(&result.mcp_servers);
                }
            }
            if let Some(hub) = &inner.mcp_hub {
                hub.changed();
            }
        }
        *lock(&inner.acp_agents) = result.acp_agents.clone();
        if let Some(hub) = &inner.mcp_hub {
            hub.acp().changed();
        }
        Ok((Self { inner }, result))
    }

    /// The runtime's ID.
    pub(crate) fn runtime_id(&self) -> &str {
        &self.inner.runtime_id
    }

    /// Sends the runtime `settings`, the daemon's configuration of it now,
    /// as `runtime/settings_changed`, and lists its MCP servers with their
    /// new definitions. A runtime older than runtime protocol 1.10.0 does
    /// not take them; it gets them when it next connects.
    pub(crate) fn update_settings(&self, settings: &RuntimeSettings) {
        lock(&self.inner.mcp).definitions = mcp_definitions(settings);
        if let Some(hub) = &self.inner.mcp_hub {
            hub.changed();
        }
        let takes_changes = self
            .inner
            .protocol_version
            .get()
            .is_some_and(|version| *version >= SETTINGS_CHANGED_SINCE);
        if takes_changes {
            self.inner.peer.notify_detached(
                method::SETTINGS_CHANGED,
                &protocol::RuntimeSettingsChangedParams {
                    settings: settings.clone(),
                },
            );
        }
    }

    /// What the daemon knows of the runtime's shell environment: its
    /// protocol version and the report of its latest capture.
    pub(crate) fn shell_environment(&self) -> super::registry::RuntimeShellEnvironment {
        super::registry::RuntimeShellEnvironment {
            protocol_version: self.inner.protocol_version.get().copied(),
            report: lock(&self.inner.shell_environment).clone(),
        }
    }

    /// Asks the runtime to capture the user's shell environment again; a
    /// runtime older than runtime protocol 1.12.0 does not capture.
    pub(crate) fn refresh_shell_environment(&self) {
        let captures = self
            .inner
            .protocol_version
            .get()
            .is_some_and(|version| *version >= SHELL_ENVIRONMENT_SINCE);
        if captures {
            self.inner
                .peer
                .notify_detached(method::SHELL_ENVIRONMENT_REFRESH, &protocol::Empty {});
        }
    }

    /// The ACP agents the runtime reported last.
    pub(crate) fn acp_agents(&self) -> Vec<protocol::AcpAgentReport> {
        lock(&self.inner.acp_agents).clone()
    }

    /// Sends one of the `agent/*` requests and waits up to `deadline` for
    /// its reply.
    pub(crate) async fn agent_request<P, R>(
        &self,
        method: &str,
        params: &P,
        deadline: Duration,
    ) -> Result<R, String>
    where
        P: serde::Serialize + Sync,
        R: serde::de::DeserializeOwned,
    {
        self.inner
            .request_within(method, params, deadline)
            .await
            .map_err(|error| match error {
                RpcError::Remote { message, data, .. } => {
                    let detail = data
                        .as_ref()
                        .and_then(|data| data.get("detail"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned);
                    detail.unwrap_or(message)
                }
                other => other.to_string(),
            })
    }

    /// Sends one of the `agent/*` notifications.
    pub(crate) async fn agent_notify<P: serde::Serialize + Sync>(
        &self,
        method: &str,
        params: &P,
    ) -> Result<(), String> {
        self.inner
            .peer
            .notify(method, params)
            .await
            .map_err(|error| error.to_string())
    }

    /// Connects a plugin over `connection` and runs its `plugin/initialize`
    /// handshake. The plugin's tools then run over the runtime protocol's
    /// `tool/*` messages and its producers as `plugin:<name>`; what only
    /// plugins send goes to `extension`. `producer_messaging` is whether its
    /// configuration lets it produce. Also returns a diagnostic for each
    /// entry of the reply this daemon does not know and ignored.
    pub(crate) async fn initialize_plugin(
        connection: RuntimeConnection,
        name: &str,
        producer_messaging: bool,
        interception_timeout: Duration,
        shutdown_grace: Duration,
        extension: Arc<dyn ClientExtension>,
        start: PluginStart,
    ) -> Result<PluginHandshake, String> {
        let (peer, incoming) = Peer::start(connection.transport);
        let source = cookie_agent_protocol::ProducerSource::plugin(name)
            .map_err(|error| format!("invalid plugin name: {error}"))?;
        let inner = Arc::new(ClientInner {
            peer,
            runtime_id: name.to_owned(),
            epoch: NEXT_CONNECTION_EPOCH.fetch_add(1, Ordering::Relaxed),
            producer_source: OnceLock::from(source),
            extension: OnceLock::from(extension),
            producers: Mutex::default(),
            diagnostics: connection.diagnostics,
            shutdown_grace,
            capabilities: OnceLock::from(Vec::new()),
            platform: Mutex::default(),
            home: Mutex::default(),
            tools: Mutex::default(),
            executions: Mutex::default(),
            presentations: Mutex::default(),
            mcp: Mutex::default(),
            mcp_hub: None,
            mcp_retries: AtomicUsize::new(0),
            mcp_settled: Notify::new(),
            liveness: OnceLock::new(),
            probe: super::liveness::Probe::default(),
            acp_agents: Mutex::default(),
            protocol_version: OnceLock::new(),
            files: std::sync::atomic::AtomicBool::new(false),
            fs_http_transfer: std::sync::atomic::AtomicBool::new(false),
            net: std::sync::atomic::AtomicBool::new(false),
            browse: std::sync::atomic::AtomicBool::new(false),
            filesystem: OnceLock::new(),
            mcp_on_demand: std::sync::atomic::AtomicBool::new(false),
            shell_environment: Mutex::default(),
        });
        tokio::spawn(handle_incoming(Arc::downgrade(&inner), incoming));
        let client = Self { inner };
        let failed = |reason: &dyn std::fmt::Display| {
            client
                .inner
                .annotate(&format!("plugin `{name}`: handshake failed: {reason}"))
        };
        let reply: serde_json::Value = client
            .inner
            .peer
            .request(
                cookie_agent_protocol::PLUGIN_INITIALIZE_METHOD,
                &cookie_agent_protocol::ExtensionInitializeParams {
                    protocol_version: cookie_agent_protocol::PLUGIN_PROTOCOL_VERSION,
                    engine_version: env!("CARGO_PKG_VERSION").to_owned(),
                    features: producer_messaging
                        .then(|| cookie_agent_protocol::FEATURE_PRODUCER_MESSAGING.to_owned())
                        .into_iter()
                        .collect(),
                    interception_timeout_ms: u64::try_from(interception_timeout.as_millis())
                        .unwrap_or(u64::MAX),
                    ui_base_url: start.ui_base_url,
                    settings: start.settings,
                },
            )
            .await
            .map_err(|error| failed(&error))?;
        let mut reply = reply;
        let mut intercept_notes = take_unusable_intercepts(&mut reply);
        intercept_notes.extend(take_unreadable_event_patterns(&mut reply));
        let result: cookie_agent_protocol::ExtensionInitializeResult =
            read_handshake(cookie_agent_protocol::PLUGIN_PROTOCOL_VERSION, reply)
                .map_err(|reason| failed(&reason))?;
        let notes = result
            .features
            .iter()
            .filter(|feature| *feature != cookie_agent_protocol::FEATURE_SETTINGS_LIVE)
            .map(|feature| {
                format!(
                    "the plugin declares feature `{feature}`, which this daemon does not know; \
                     it is ignored"
                )
            })
            .chain(intercept_notes)
            .collect();
        if result.name != name {
            return Err(format!(
                "plugin name mismatch: configured `{name}`, reported `{}`",
                result.name
            ));
        }
        lock(&client.inner.tools)
            .entry(None)
            .or_insert_with(|| Arc::new(result.tools.clone().into()));
        lock(&client.inner.producers).declared =
            producer_messaging && result.capabilities.producer_messaging;
        Ok(PluginHandshake {
            client,
            result,
            notes,
        })
    }

    /// Sends request `method` with `params` and returns its raw result.
    pub(crate) async fn request_value<P: serde::Serialize + Sync>(
        &self,
        method: &str,
        params: &P,
    ) -> Result<serde_json::Value, RpcError> {
        self.inner.peer.request(method, params).await
    }

    /// Sends notification `method` with `params` as they are.
    pub(crate) async fn notify_raw(
        &self,
        method: &str,
        params: &serde_json::value::RawValue,
    ) -> Result<(), RpcError> {
        self.inner.peer.notify(method, params).await
    }

    /// The tools a plugin declares, as one provider.
    pub(crate) fn tool_provider(&self) -> Arc<dyn ToolProvider> {
        Arc::new(RemoteToolProvider {
            client: self.clone(),
            instance: None,
            composition_source: None,
        })
    }

    /// Whether the runtime hosts runtime-scoped MCP servers, whose tools
    /// are its own.
    fn shares_tools(&self) -> bool {
        lock(&self.inner.mcp)
            .runtime
            .iter()
            .any(|server| server.scope == Some(McpServerScope::Runtime))
    }

    /// What the runtime offers.
    pub(crate) fn capabilities(&self) -> Vec<RuntimeCapabilityInfo> {
        self.inner.capabilities.get().cloned().unwrap_or_default()
    }

    /// Opens `capability` for `workspace` and returns the instance. The
    /// error is the runtime's reason when it answered, and a lost
    /// connection otherwise.
    pub(crate) async fn open(
        &self,
        capability: &CapabilityName,
        workspace: Option<&Path>,
    ) -> Result<StartedRuntime, StartError> {
        let offered = self
            .capabilities()
            .into_iter()
            .find(|offered| &offered.name == capability)
            .ok_or_else(|| {
                StartError::Open(format!("the runtime offers no capability `{capability}`"))
            })?;
        let result: CapabilityOpenResult = self
            .inner
            .peer
            .request(
                method::CAPABILITY_OPEN,
                &CapabilityOpenParams {
                    capability: capability.clone(),
                    workspace: workspace.map(|path| path.to_string_lossy().into_owned()),
                },
            )
            .await
            .map_err(|error| match error {
                // The runtime's own reason says more than the registry's
                // message for `capability_open_failed`.
                RpcError::Remote { .. } => StartError::Open(
                    error
                        .detail()
                        .map_or_else(|| error.to_string(), str::to_owned),
                ),
                lost => StartError::Connect(format!("{}: {lost}", self.inner.peer_name())),
            })?;
        let attachment_name = cookie_agent_protocol::AttachmentName::new(
            result.attachment_name.as_str(),
        )
        .map_err(|_| {
            StartError::Open(format!(
                "the runtime reported invalid attachment name `{}`",
                result.attachment_name
            ))
        })?;
        let skills = skill_registry(result.skills).map_err(StartError::Open)?;
        let platform = self.platform();
        let workspace = result
            .workspace
            .clone()
            .map(|root| WorkspaceContext::reported(PathBuf::from(root), platform));
        // A notification the runtime sent after its reply may already have
        // been handled; it is newer than the reply.
        lock(&self.inner.tools)
            .entry(Some(result.instance.clone()))
            .or_insert_with(|| Arc::new(result.tools.into()));
        let failed = {
            let mut mcp = lock(&self.inner.mcp);
            let instance = mcp.instances.entry(result.instance.clone()).or_default();
            instance.workspace.clone_from(&result.workspace);
            instance
                .servers
                .get_or_insert_with(|| result.mcp_servers.clone())
                .iter()
                .filter(|server| server.state == protocol::McpServerState::Failed)
                .map(|server| {
                    (
                        server.name.clone(),
                        server.message.clone().unwrap_or_default(),
                    )
                })
                .collect::<Vec<_>>()
        };
        if let Some(hub) = &self.inner.mcp_hub {
            for (server, reason) in failed {
                hub.failed(self.inner.mcp_failure(&result.instance, server, reason));
            }
            if !result.mcp_servers.is_empty() {
                hub.changed();
            }
        }
        let shared = self.shares_tools().then(|| SharedTools {
            info: Arc::new(
                RuntimeInfo::new(
                    &self.inner.runtime_id,
                    capability.clone(),
                    offered.kind.clone(),
                    &self.inner.runtime_id,
                    None,
                )
                .with_home(self.home()),
            ),
            provider: Arc::new(RemoteToolProvider {
                client: self.clone(),
                instance: None,
                composition_source: Some(self.inner.runtime_id.clone()),
            }),
        });
        let info = RuntimeInfo::new(
            &self.inner.runtime_id,
            capability.clone(),
            offered.kind,
            attachment_name.as_str(),
            workspace,
        )
        .with_home(self.home());
        Ok(StartedRuntime {
            info,
            providers: vec![Arc::new(RemoteToolProvider {
                client: self.clone(),
                instance: Some(result.instance.clone()),
                composition_source: None,
            })],
            shared,
            skills,
            connection: Some(InstanceConnection {
                client: self.clone(),
                instance: Some(result.instance),
            }),
        })
    }

    /// The operating system the runtime reported.
    /// The operating system the runtime reported, as
    /// `std::env::consts::OS` names it.
    pub(crate) fn platform(&self) -> Option<String> {
        lock(&self.inner.platform).clone()
    }

    /// The home directory the runtime reported, when it reported a valid
    /// one.
    pub(crate) fn home(&self) -> Option<String> {
        lock(&self.inner.home).clone()
    }

    /// What the process last wrote outside the protocol.
    pub(crate) fn diagnostics(&self) -> Option<String> {
        self.inner
            .diagnostics
            .as_ref()
            .and_then(DiagnosticTail::text)
    }

    /// A plugin that stops reading can block even enqueueing `plugin/shutdown`.
    /// Give sending and waiting for exit a single grace period.
    pub(crate) async fn shutdown_plugin(&self) {
        let peer = &self.inner.peer;
        let shutdown = async {
            let _ = peer
                .notify(cookie_agent_protocol::PLUGIN_SHUTDOWN_METHOD, &Empty {})
                .await;
            peer.closed().await
        };
        if tokio::time::timeout(self.inner.shutdown_grace, shutdown)
            .await
            .is_err()
        {
            peer.close_with("plugin shutdown timed out");
        }
    }

    /// This connection's producer epoch.
    pub(crate) fn epoch(&self) -> u64 {
        self.inner.epoch
    }

    /// The runtime declared producer messaging.
    pub(crate) fn produces(&self) -> bool {
        lock(&self.inner.producers).declared
    }

    /// The runtime's producer recovery state; `None` when it does not
    /// produce. A closed connection is `starting`: its work is unknown
    /// until the instance reconnects and recovers.
    pub(crate) fn producer_status(&self) -> Option<ProducerSourceStatus> {
        let state = lock(&self.inner.producers);
        if !state.declared {
            return None;
        }
        if self.inner.peer.is_closed() {
            return Some(ProducerSourceStatus::Starting);
        }
        Some(state.status.unwrap_or(ProducerSourceStatus::Starting))
    }

    /// Opens producer messaging on a connection whose runtime declared it:
    /// its requests go to `host` from now on, and the runtime is told to
    /// recover. Returns whether it opened now.
    pub(crate) fn start_producers(&self, host: &Arc<RuntimeProducerHost>) -> bool {
        {
            let mut state = lock(&self.inner.producers);
            if !state.declared || state.host.is_some() || self.inner.peer.is_closed() {
                return false;
            }
            state.host = Some(Arc::clone(host));
            state.status = Some(ProducerSourceStatus::Starting);
        }
        self.inner
            .peer
            .notify_detached(method::PRODUCER_RECOVERY_START, &Empty {});
        true
    }

    /// The MCP servers instance `instance` hosts, with their last reported
    /// status.
    fn mcp_servers(&self, instance: &str) -> Vec<HostedMcpServer> {
        let mcp = lock(&self.inner.mcp);
        let Some(hosted) = mcp.instances.get(instance) else {
            return Vec::new();
        };
        hosted
            .servers
            .iter()
            .flatten()
            .map(|report| HostedMcpServer {
                runtime_id: self.inner.runtime_id.clone(),
                workspace: hosted.workspace.clone(),
                definition: mcp.definitions.get(&report.name).cloned(),
                report: report.clone(),
            })
            .collect()
    }

    /// Every MCP server the runtime is configured with, as `mcp.server.list`
    /// shows them without a workspace: the runtime-scoped ones live, the
    /// workspace-scoped ones as configured.
    pub(crate) fn runtime_mcp_servers(&self) -> Vec<cookie_agent_protocol::McpServerInfo> {
        let mcp = lock(&self.inner.mcp);
        mcp.runtime
            .iter()
            .filter_map(|report| {
                crate::config_store::hosted_to_wire(HostedMcpServer {
                    runtime_id: self.inner.runtime_id.clone(),
                    workspace: None,
                    definition: mcp.definitions.get(&report.name).cloned(),
                    report: report.clone(),
                })
            })
            .collect()
    }

    /// Asks the runtime to reconnect its runtime-scoped MCP server `server`
    /// now and waits for the attempt. A workspace-scoped one runs in each
    /// instance, so it is reconnected there.
    pub(crate) async fn reconnect_runtime_mcp(&self, server: &str) -> Result<(), EngineError> {
        let scope = lock(&self.inner.mcp)
            .runtime
            .iter()
            .find(|report| report.name == server)
            .map(|report| report.scope.unwrap_or_default());
        match scope {
            Some(McpServerScope::Runtime) => {}
            Some(McpServerScope::Workspace) => {
                return Err(EngineError::Mcp(format!(
                    "MCP server `{server}` of runtime `{}` starts when a workspace opens; \
                     reconnect it in a workspace",
                    self.inner.runtime_id
                )));
            }
            None => {
                return Err(EngineError::Mcp(format!(
                    "runtime `{}` has no MCP server `{server}`",
                    self.inner.runtime_id
                )));
            }
        }
        let outcome: Outcome = self
            .inner
            .request_within(
                method::RUNTIME_MCP_RECONNECT,
                &RuntimeMcpReconnectParams {
                    server: Some(server.to_owned()),
                },
                MCP_RECONNECT_DEADLINE,
            )
            .await
            .map_err(|error| EngineError::Mcp(format!("{}: {error}", self.inner.peer_name())))?;
        outcome
            .into_result()
            .map_err(|error| EngineError::Mcp(error.to_string()))
    }

    /// Asks the runtime to retry its failed runtime-scoped MCP servers, as
    /// when a session that uses it is created or opened, once at a time;
    /// [`Self::mcp_settled`] waits for the attempts.
    fn retry_failed_runtime_mcp(&self) {
        {
            let mut mcp = lock(&self.inner.mcp);
            let any_failed = mcp.runtime.iter().any(|server| {
                server.scope == Some(McpServerScope::Runtime)
                    && server.state == protocol::McpServerState::Failed
            });
            if !any_failed || mcp.runtime_retrying {
                return;
            }
            mcp.runtime_retrying = true;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            lock(&self.inner.mcp).runtime_retrying = false;
            return;
        };
        self.inner.mcp_retries.fetch_add(1, Ordering::AcqRel);
        let retry = McpRetry(Arc::clone(&self.inner));
        handle.spawn(async move {
            let _ = retry
                .0
                .request_within::<_, Outcome>(
                    method::RUNTIME_MCP_RECONNECT,
                    &RuntimeMcpReconnectParams { server: None },
                    MCP_RECONNECT_DEADLINE,
                )
                .await;
            lock(&retry.0.mcp).runtime_retrying = false;
            drop(retry);
        });
    }

    /// Asks the runtime to reconnect MCP server `server` of instance
    /// `instance` now and waits for the attempt.
    async fn reconnect_mcp(&self, instance: &str, server: &str) -> Result<(), EngineError> {
        let outcome: Outcome = self
            .inner
            .request_within(
                method::MCP_RECONNECT,
                &McpReconnectParams {
                    instance: instance.to_owned(),
                    server: Some(server.to_owned()),
                },
                MCP_RECONNECT_DEADLINE,
            )
            .await
            .map_err(|error| EngineError::Mcp(format!("{}: {error}", self.inner.peer_name())))?;
        outcome
            .into_result()
            .map_err(|error| EngineError::Mcp(error.to_string()))
    }

    /// Asks the runtime to retry the failed MCP servers of instance
    /// `instance`, as when a session that uses it is created or opened;
    /// [`Self::mcp_settled`] waits for the attempts.
    fn retry_failed_mcp(&self, instance: &str) {
        let any_failed = lock(&self.inner.mcp)
            .instances
            .get(instance)
            .and_then(|hosted| hosted.servers.as_ref())
            .into_iter()
            .flatten()
            .any(|server| server.state == protocol::McpServerState::Failed);
        if !any_failed {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        self.inner.mcp_retries.fetch_add(1, Ordering::AcqRel);
        let retry = McpRetry(Arc::clone(&self.inner));
        let params = McpReconnectParams {
            instance: instance.to_owned(),
            server: None,
        };
        handle.spawn(async move {
            let _ = retry
                .0
                .request_within::<_, Outcome>(
                    method::MCP_RECONNECT,
                    &params,
                    MCP_RECONNECT_DEADLINE,
                )
                .await;
            drop(retry);
        });
    }

    fn mcp_on_demand(&self) -> bool {
        self.inner
            .mcp_on_demand
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// The servers of `instance` and of its runtime, by name.
    fn mcp_candidates(&self, instance: &str) -> (Vec<String>, Vec<String>) {
        let mcp = lock(&self.inner.mcp);
        let own = mcp
            .instances
            .get(instance)
            .and_then(|hosted| hosted.servers.as_ref())
            .into_iter()
            .flatten()
            .filter(|server| server.scope != Some(McpServerScope::Runtime))
            .map(|server| server.name.clone())
            .collect();
        let shared = mcp
            .runtime
            .iter()
            .filter(|server| server.scope == Some(McpServerScope::Runtime))
            .map(|server| server.name.clone())
            .collect();
        (own, shared)
    }

    /// `mcp/wanted` for `instance` (`None`: the runtime-scoped servers),
    /// counted as a retry that runs wait for.
    fn want_mcp(&self, instance: Option<String>, servers: Vec<String>) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        self.inner.mcp_retries.fetch_add(1, Ordering::AcqRel);
        let retry = McpRetry(Arc::clone(&self.inner));
        let params = protocol::McpWantedParams { instance, servers };
        handle.spawn(async move {
            let _ = retry
                .0
                .request_within::<_, Outcome>(method::MCP_WANTED, &params, MCP_RECONNECT_DEADLINE)
                .await;
            drop(retry);
        });
    }

    /// Waits until every retry [`Self::retry_failed_mcp`] started has
    /// finished, or the connection ended.
    pub(crate) async fn mcp_settled(&self) {
        while self.inner.mcp_retries.load(Ordering::Acquire) != 0 {
            let notified = self.inner.mcp_settled.notified();
            if self.inner.mcp_retries.load(Ordering::Acquire) == 0 {
                break;
            }
            notified.await;
        }
    }

    /// Whether the connection has ended.
    pub(crate) fn is_closed(&self) -> bool {
        self.inner.peer.is_closed()
    }

    /// Watches the connection's liveness with `liveness` until it ends; see
    /// `super::liveness`. A connection is watched once.
    pub(crate) fn keep_alive(&self, liveness: super::Liveness) {
        if self.inner.liveness.set(liveness).is_err() {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(super::liveness::watch(
                self.inner.peer.clone(),
                liveness,
                self.inner.probe.clone(),
            ));
        }
    }

    /// Marks the connection suspect: a watched one is checked at once.
    pub(crate) fn suspect(&self) {
        self.inner.suspect();
    }

    /// Checks that the connection is live before something new depends on
    /// it (see `super::liveness::verify`); one that is not watched counts
    /// as live while it is open. The error is why it is not live.
    pub(crate) async fn verify_live(&self) -> Result<(), String> {
        match self.inner.liveness.get() {
            Some(liveness) => super::liveness::verify(&self.inner.peer, *liveness).await,
            None if self.is_closed() => Err("its connection ended".to_owned()),
            None => Ok(()),
        }
    }

    /// When a frame last arrived from the runtime, on the wall clock.
    pub(crate) fn last_heard_at(&self) -> jiff::Timestamp {
        let silent = self.inner.peer.last_heard().elapsed();
        let now = jiff::Timestamp::now();
        jiff::SignedDuration::try_from(silent)
            .ok()
            .and_then(|silent| now.checked_sub(silent).ok())
            .unwrap_or(now)
    }

    /// Waits for the connection to end and returns why it did, followed by
    /// what the runtime last wrote outside the protocol.
    pub(crate) fn closed(&self) -> impl std::future::Future<Output = String> + Send + 'static {
        let peer = self.inner.peer.clone();
        let diagnostics = self.inner.diagnostics.clone();
        async move {
            let reason = peer.closed().await;
            match diagnostics {
                Some(tail) => tail.annotate(&reason),
                None => reason,
            }
        }
    }

    /// Asks the runtime to stop and waits up to its shutdown grace for the
    /// answer, then closes the connection; a runtime process that has not
    /// exited after another grace is killed.
    pub(crate) async fn shutdown(&self) {
        let _ = tokio::time::timeout(
            self.inner.shutdown_grace,
            self.inner
                .peer
                .request::<_, Empty>(method::SHUTDOWN, &Empty {}),
        )
        .await;
        self.inner.peer.close();
    }

    /// Instance `instance`'s `AGENTS.md` context for a run of `preset`.
    async fn agent_md(
        &self,
        instance: &str,
        preset: Option<&str>,
        root_only: bool,
    ) -> Result<Option<AgentMdContext>, EngineError> {
        let reply: Result<ContextResult, RpcError> = self
            .inner
            .request_within(
                method::CONTEXT,
                &ContextParams {
                    instance: instance.to_owned(),
                    preset: preset.map(str::to_owned),
                    root_only,
                },
                REQUEST_DEADLINE,
            )
            .await;
        match reply {
            Ok(context) => Ok(Some(AgentMdContext {
                entries: context.agent_md,
                skipped: context.skipped,
            })),
            // A runtime that is gone, or does not answer, publishes nothing,
            // its context included.
            Err(RpcError::Closed(_)) => Ok(None),
            Err(error) if error.data_code() == Some(errors::CONTEXT_FAILED.code) => {
                let reason = format!("{}: {error}", self.inner.peer_name());
                match error.data_member("path") {
                    Some(path) => Err(EngineError::AgentMdIo {
                        path: PathBuf::from(path),
                        source: std::io::Error::other(reason),
                    }),
                    None => Err(EngineError::Runtime(reason)),
                }
            }
            Err(error) => Err(EngineError::Runtime(format!(
                "{} context: {error}",
                self.inner.peer_name()
            ))),
        }
    }
}

/// Legacy peers report the absolute remote path for a skip. Compare it
/// without interpreting a remote Windows path using the daemon's OS.
fn is_workspace_agent_md_path(workspace: &str, path: &str, root_only: bool) -> bool {
    if root_only {
        return path == "AGENTS.md";
    }
    path.strip_prefix(workspace).is_some_and(|suffix| {
        if workspace.ends_with(['/', '\\']) {
            suffix == "AGENTS.md"
        } else {
            matches!(suffix, "/AGENTS.md" | "\\AGENTS.md")
        }
    })
}

/// The skills a runtime reported, parsed with the daemon's rules.
fn skill_registry(skills: RuntimeSkills) -> Result<SkillRegistry, String> {
    let documents = skills
        .skills
        .into_iter()
        .map(|skill| {
            cookie_agent_config::parse_skill_document(
                &skill.document,
                skill.source,
                Path::new(&skill.path),
                Path::new(&skill.base_dir),
                skill
                    .supporting_files
                    .into_iter()
                    .map(PathBuf::from)
                    .collect(),
            )
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("the runtime reported an invalid skill: {error}"))?;
    let discoveries = skills
        .discoveries
        .into_iter()
        .map(|discovery| SkillDiscovery {
            name: discovery.name,
            source: discovery.source,
            path: PathBuf::from(discovery.path),
            precedence_winner: discovery.precedence_winner,
        })
        .collect();
    SkillRegistry::from_parts(documents, discoveries).map_err(|error| error.to_string())
}

async fn handle_incoming(
    client: Weak<ClientInner>,
    mut incoming: tokio::sync::mpsc::Receiver<Incoming>,
) {
    while let Some(message) = incoming.recv().await {
        let Some(client) = client.upgrade() else {
            return;
        };
        match message {
            Incoming::Request(request) => {
                tokio::spawn(async move { client.handle_request(request).await });
            }
            Incoming::Notification(notification) => {
                if !client.handle_notification(&notification)
                    && let Some(extension) = client.extension.get().cloned()
                {
                    extension.notification(
                        RuntimeClient {
                            inner: Arc::clone(&client),
                        },
                        notification,
                    );
                }
            }
        }
    }
    if let Some(client) = client.upgrade() {
        client.connection_lost();
    }
}

impl ClientInner {
    /// Reports something the daemon could not do with a message the peer
    /// sent: a plugin's reason shows it; a runtime's goes to the daemon's
    /// log.
    fn diagnostic(&self, message: String) {
        match self.extension.get() {
            Some(extension) => extension.diagnostic(message),
            None => eprintln!("cookie-agent: {}: {message}", self.peer_name()),
        }
    }

    /// How errors name the peer: `runtime `<id>`` or `plugin `<name>``.
    fn peer_name(&self) -> String {
        if self.extension.get().is_some() {
            format!("plugin `{}`", self.runtime_id)
        } else {
            format!("runtime `{}`", self.runtime_id)
        }
    }

    /// `reason` followed by what the process last wrote outside the protocol.
    fn annotate(&self, reason: &str) -> String {
        match &self.diagnostics {
            Some(tail) => tail.annotate(reason),
            None => reason.to_owned(),
        }
    }

    /// Marks the connection suspect: a watched one is checked at once.
    fn suspect(&self) {
        if self.liveness.get().is_some() {
            self.probe.suspect();
        }
    }

    /// Sends request `method` and waits up to `deadline` for its reply. A
    /// runtime that does not answer in time fails it as gone, with a reason
    /// that says so, and its connection is checked at once.
    async fn request_within<P, R>(
        &self,
        method: &str,
        params: &P,
        deadline: Duration,
    ) -> Result<R, RpcError>
    where
        P: serde::Serialize + ?Sized + Sync,
        R: serde::de::DeserializeOwned,
    {
        match tokio::time::timeout(deadline, self.peer.request(method, params)).await {
            Ok(reply) => reply,
            Err(_) => {
                self.suspect();
                Err(RpcError::Closed(format!(
                    "it did not answer `{method}` within {}",
                    cookie_agent_protocol::diagnostics::duration(deadline)
                )))
            }
        }
    }

    fn mcp_failure(&self, instance: &str, server: String, reason: String) -> McpServerFailure {
        McpServerFailure {
            runtime_id: self.runtime_id.clone(),
            workspace: lock(&self.mcp)
                .instances
                .get(instance)
                .and_then(|hosted| hosted.workspace.clone()),
            server,
            reason,
        }
    }

    fn unavailable(&self, error: &RpcError) -> ToolError {
        match error {
            RpcError::Closed(reason) => ToolError::runtime_unavailable(format!(
                "{} is unavailable: {reason}",
                self.peer_name()
            )),
            other => ToolError::execution(format!("{}: {other}", self.peer_name())),
        }
    }

    async fn handle_request(self: Arc<Self>, request: IncomingRequest) {
        let result = match request.method.as_str() {
            method::TOOL_PROGRESS => self.call_progress(&request).await.and_then(|outcome| {
                serde_json::to_value(outcome)
                    .map_err(|error| errors::INTERNAL.error().detail(error.to_string()).into())
            }),
            method::PRODUCER_REGISTER
            | method::PRODUCER_SEND
            | method::PRODUCER_UNREGISTER
            | method::PRODUCER_DISCARD => self.call_producer(&request).await,
            method::PRODUCER_RECOVERY_COMPLETE => self
                .complete_producer_recovery(&request)
                .map(|()| serde_json::json!({})),
            other => Err(errors::UNKNOWN_METHOD.error().field("method", other).into()),
        };
        let _ = match result {
            Ok(outcome) => request.respond(&outcome).await,
            Err(error) => request.fail(error).await,
        };
    }

    /// Handles a notification the runtime protocol defines; returns whether
    /// it was one. Declarations are information and read tolerantly;
    /// `tool/detachable` is a command and read strictly. What cannot be read,
    /// or comes from the wrong kind of peer, is reported and ignored.
    fn handle_notification(self: &Arc<Self>, notification: &IncomingNotification) -> bool {
        let plugin = self.extension.get().is_some();
        let ignored = |reason: &dyn std::fmt::Display| {
            self.diagnostic(format!("ignored `{}`: {reason}", notification.method));
        };
        match notification.method.as_str() {
            // A plugin's implicit instance.
            method::TOOLS_CHANGED if plugin => match notification.params::<RuntimeTools>() {
                Ok(tools) => {
                    lock(&self.tools).insert(None, Arc::new(tools.into()));
                }
                Err(error) => ignored(&error),
            },
            // The runtime's own tools: those of its runtime-scoped MCP
            // servers.
            method::TOOLS_CHANGED => match notification.params::<RuntimeTools>() {
                Ok(tools) => {
                    lock(&self.tools).insert(None, Arc::new(tools.into()));
                }
                Err(error) => ignored(&error),
            },
            method::CAPABILITY_TOOLS_CHANGED
            | method::MCP_CHANGED
            | method::RUNTIME_MCP_CHANGED
                if plugin =>
            {
                ignored(&"only a runtime sends it");
            }
            method::AGENTS_CHANGED
            | method::AGENT_MESSAGE
            | method::AGENT_EXITED
            | method::AGENT_MCP
            | method::AGENT_MCP_CLOSED
            | method::SHELL_ENVIRONMENT
                if plugin =>
            {
                ignored(&"only a runtime sends it");
            }
            method::SHELL_ENVIRONMENT => {
                match notification.params::<protocol::ShellEnvironmentReport>() {
                    Ok(report) => *lock(&self.shell_environment) = Some(report),
                    Err(error) => ignored(&error),
                }
            }
            method::AGENTS_CHANGED => {
                match notification.params::<protocol::AgentsChangedParams>() {
                    Ok(params) => {
                        *lock(&self.acp_agents) = params.agents;
                        if let Some(hub) = &self.mcp_hub {
                            hub.acp().changed();
                        }
                    }
                    Err(error) => ignored(&error),
                }
            }
            method::AGENT_MESSAGE
            | method::AGENT_EXITED
            | method::AGENT_MCP
            | method::AGENT_MCP_CLOSED => {
                self.relay(notification, &ignored);
            }
            method::NET_ACCEPTED
            | method::NET_DATA
            | method::NET_ACK
            | method::NET_CLOSE
            | method::NET_DATAGRAM
                if plugin =>
            {
                ignored(&"only a runtime sends it");
            }
            method::NET_ACCEPTED
            | method::NET_DATA
            | method::NET_ACK
            | method::NET_CLOSE
            | method::NET_DATAGRAM => {
                self.relay_net(notification, &ignored);
            }
            method::RUNTIME_MCP_CHANGED => match notification.params() {
                Ok(RuntimeMcpChangedParams { servers, failures }) => {
                    lock(&self.mcp).runtime = servers;
                    if let Some(hub) = &self.mcp_hub {
                        hub.changed();
                        for failure in failures {
                            hub.failed(McpServerFailure {
                                runtime_id: self.runtime_id.clone(),
                                workspace: None,
                                server: failure.server,
                                reason: failure.reason,
                            });
                        }
                    }
                }
                Err(error) => ignored(&error),
            },
            method::CAPABILITY_TOOLS_CHANGED => match notification.params() {
                Ok(CapabilityToolsChangedParams { instance, tools }) => {
                    lock(&self.tools).insert(Some(instance), Arc::new(tools.into()));
                }
                Err(error) => ignored(&error),
            },
            method::MCP_CHANGED => match notification.params() {
                Ok(McpChangedParams {
                    instance,
                    servers,
                    failures,
                }) => {
                    lock(&self.mcp)
                        .instances
                        .entry(instance.clone())
                        .or_default()
                        .servers = Some(servers);
                    if let Some(hub) = &self.mcp_hub {
                        hub.changed();
                        for failure in failures {
                            hub.failed(self.mcp_failure(&instance, failure.server, failure.reason));
                        }
                    }
                }
                Err(error) => ignored(&error),
            },
            method::TOOL_DETACHABLE => match notification.command::<DetachableParams>() {
                Ok(DetachableParams {
                    prepared_id,
                    note,
                    reports_itself,
                }) => {
                    if let Some(host) = lock(&self.executions).get(&prepared_id) {
                        host.detach
                            .reached_with(cookie_agent_runtime_api::Detachable {
                                note,
                                reports_itself,
                                // The runtime protocol carries no interrupt
                                // result: the host writes its generic one.
                                on_user_interrupt: None,
                            });
                    }
                }
                Err(error) => ignored(&error),
            },
            _ => return false,
        }
        true
    }

    /// Hands a producer operation to the engine once it opened producer
    /// messaging on this connection.
    async fn call_producer(
        &self,
        request: &IncomingRequest,
    ) -> Result<serde_json::Value, RpcError> {
        let host = lock(&self.producers).host.clone().ok_or_else(|| {
            producer_rejected("producer messaging has not started on this connection")
        })?;
        let source = self
            .producer_source
            .get()
            .cloned()
            .ok_or_else(|| RpcError::from(errors::NOT_INITIALIZED.error()))?;
        // Commands: refused with the path of what their schema does not list.
        match request.method.as_str() {
            method::PRODUCER_REGISTER => drop(request.command::<ProducerRegisterParams>()?),
            method::PRODUCER_SEND => drop(request.command::<ProducerSendParams>()?),
            method::PRODUCER_UNREGISTER => drop(request.command::<ProducerUnregisterParams>()?),
            method::PRODUCER_DISCARD => drop(request.command::<ProducerDiscardParams>()?),
            _ => {}
        }
        (host.call)(RuntimeProducerCall {
            source,
            epoch: self.epoch,
            method: request.method.clone(),
            params: request.params()?,
        })
        .await
        .map_err(producer_rejected)
    }

    /// Records the runtime's recovery outcome. A repeat of the same outcome
    /// is accepted; a different one is not.
    fn complete_producer_recovery(&self, request: &IncomingRequest) -> Result<(), RpcError> {
        let RecoveryCompleteParams { outcome } = request.command()?;
        let host = {
            let mut state = lock(&self.producers);
            let Some(host) = state.host.clone() else {
                return Err(producer_rejected(
                    "producer recovery has not started on this connection",
                ));
            };
            if let Some(previous) = &state.outcome {
                return if *previous == outcome {
                    Ok(())
                } else {
                    Err(producer_rejected("recovery outcome already reported"))
                };
            }
            state.status = Some(match outcome {
                RecoveryOutcome::Ready => ProducerSourceStatus::Ready,
                RecoveryOutcome::Failed { .. } => ProducerSourceStatus::Failed,
            });
            state.outcome = Some(outcome);
            host
        };
        (host.changed)();
        Ok(())
    }

    async fn call_progress(&self, request: &IncomingRequest) -> Result<Outcome, RpcError> {
        let mut params: serde_json::Value = request.params()?;
        let unknown = protocol::take_unknown_progress_blocks(&mut params);
        let ToolProgressParams {
            prepared_id,
            progress,
        } = cookie_agent_protocol::strict::decode_command(params)
            .map_err(|error| RpcError::from(error.to_rpc_error()))?;
        let sink = lock(&self.executions)
            .get(&prepared_id)
            .map(|host| host.progress.clone());
        let Some(sink) = sink else {
            return Ok(Outcome::of(Err(ToolError::ProgressSinkClosed)));
        };
        sink.report_unknown_blocks(unknown);
        Ok(Outcome::of(sink.send(progress.into()).await))
    }

    /// The connection ended: calls fail through their pending replies, and
    /// its producer registrations no longer pass for live.
    fn connection_lost(self: &Arc<Self>) {
        lock(&self.executions).clear();
        let host = lock(&self.producers).host.clone();
        if let Some(host) = host {
            (host.changed)();
        }
        if let Some(hub) = &self.mcp_hub {
            if let Some(handler) = hub.acp().handler() {
                handler.connection_lost(&RuntimeClient {
                    inner: Arc::clone(self),
                });
            }
            hub.acp().changed();
            if let Some(handler) = hub.net_handler() {
                handler.connection_lost(&RuntimeClient {
                    inner: Arc::clone(self),
                });
            }
        }
    }

    /// Hands a `net/*` notification to the engine's forwards.
    fn relay_net(
        self: &Arc<Self>,
        notification: &IncomingNotification,
        ignored: &dyn Fn(&dyn std::fmt::Display),
    ) {
        let Some(handler) = self.mcp_hub.as_ref().and_then(|hub| hub.net_handler()) else {
            return;
        };
        let client = RuntimeClient {
            inner: Arc::clone(self),
        };
        let result = match notification.method.as_str() {
            method::NET_ACCEPTED => notification
                .params()
                .map(|params| handler.accepted(&client, params)),
            method::NET_DATA => notification
                .params()
                .map(|params| handler.data(&client, params)),
            method::NET_ACK => notification
                .params()
                .map(|params| handler.ack(&client, params)),
            method::NET_CLOSE => notification
                .params()
                .map(|params| handler.close(&client, params)),
            _ => notification
                .params()
                .map(|params| handler.datagram(&client, params)),
        };
        if let Err(error) = result {
            ignored(&error);
        }
    }

    /// Hands an `agent/*` notification to the engine's ACP relay handler.
    fn relay(
        self: &Arc<Self>,
        notification: &IncomingNotification,
        ignored: &dyn Fn(&dyn std::fmt::Display),
    ) {
        let Some(handler) = self.mcp_hub.as_ref().and_then(|hub| hub.acp().handler()) else {
            return;
        };
        let client = RuntimeClient {
            inner: Arc::clone(self),
        };
        let result = match notification.method.as_str() {
            method::AGENT_MESSAGE => notification
                .params()
                .map(|params| handler.message(&client, params)),
            method::AGENT_EXITED => notification
                .params()
                .map(|params| handler.exited(&client, params)),
            method::AGENT_MCP => notification
                .params()
                .map(|params| handler.mcp(&client, params)),
            _ => notification
                .params()
                .map(|params| handler.mcp_closed(&client, params)),
        };
        if let Err(error) = result {
            ignored(&error);
        }
    }

    fn remember_presentation(&self, call: ToolCallId, presentation: PreparedPresentation) {
        let mut presentations = lock(&self.presentations);
        if presentations.len() == MAX_PENDING_PRESENTATIONS {
            presentations.pop_front();
        }
        presentations.push_back((call, presentation));
    }

    fn take_presentation(&self, call: ToolCallId) -> Option<PreparedPresentation> {
        let mut presentations = lock(&self.presentations);
        let index = presentations.iter().position(|(id, _)| *id == call)?;
        presentations
            .remove(index)
            .map(|(_, presentation)| presentation)
    }

    /// Runs the call of tool `tool` the runtime prepared as `prepared_id`.
    async fn execute(
        self: &Arc<Self>,
        prepared_id: u64,
        tool: &str,
        context: ToolExecutionContext,
    ) -> Result<ToolCompletion, ToolError> {
        let ToolExecutionContext {
            session,
            run,
            progress,
            cancellation,
            turn_context,
            artifacts,
            detach,
            background,
            producers: _,
        } = context;
        let params = ExecuteParams {
            prepared_id,
            session,
            run,
            turn: turn_context.as_ref().into(),
            background,
        };
        lock(&self.executions).insert(prepared_id, ExecutionHost { progress, detach });
        let mut guard = ExecutionGuard {
            client: self,
            prepared_id,
            finished: false,
        };
        let request = self
            .peer
            .request::<_, ExecuteResult>(method::TOOL_EXECUTE, &params);
        tokio::pin!(request);
        let mut cancel_sent = false;
        let reply = loop {
            tokio::select! {
                reply = &mut request => break reply,
                () = cancellation.cancelled(), if !cancel_sent => {
                    cancel_sent = true;
                    // Never waits: a dead connection's queue may be full,
                    // and the call ends when its liveness check ends it.
                    self.peer.notify_detached(method::TOOL_CANCEL, &PreparedRef { prepared_id });
                }
            }
        };
        guard.finished = true;
        drop(guard);
        let reply = reply.map_err(|error| self.unavailable(&error))?;
        let completion = match reply.outcome {
            ExecuteOutcome::Completed(result) => result.into_completion(tool),
            ExecuteOutcome::Failed { error } => return Err(error.into()),
        };
        retain_media(artifacts.as_ref(), session, reply.media, &completion)?;
        Ok(completion)
    }
}

/// The registry's `producer_rejected`, with `reason` as its detail.
fn producer_rejected(reason: impl Into<String>) -> RpcError {
    errors::PRODUCER_REJECTED.error().detail(reason).into()
}

/// Unregisters an execution; one dropped before its reply also cancels the
/// call in the runtime, unless the call reported itself at its detach point.
struct ExecutionGuard<'a> {
    client: &'a Arc<ClientInner>,
    prepared_id: u64,
    finished: bool,
}

impl Drop for ExecutionGuard<'_> {
    fn drop(&mut self) {
        let host = lock(&self.client.executions).remove(&self.prepared_id);
        // Work that reports itself outlives the call that waited for it.
        let reports_itself = host
            .and_then(|host| host.detach.current())
            .is_some_and(|detachable| detachable.reports_itself);
        if !self.finished && !reports_itself {
            self.client.peer.notify_detached(
                method::TOOL_CANCEL,
                &PreparedRef {
                    prepared_id: self.prepared_id,
                },
            );
        }
    }
}

/// Stores the media a reply carried in the session's artifact store; the
/// result's attachments must all be among it.
fn retain_media(
    artifacts: &dyn ToolArtifacts,
    session: SessionId,
    media: Vec<InlineMedia>,
    completion: &ToolCompletion,
) -> Result<(), ToolError> {
    let mut total = 0_u64;
    let mut retained = Vec::with_capacity(media.len());
    for blob in media {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&blob.data)
            .map_err(|error| {
                ToolError::execution(format!("invalid media from runtime: {error}"))
            })?;
        total += bytes.len() as u64;
        if total > protocol::MAX_INLINE_MEDIA_BYTES {
            return Err(ToolError::resource_limit(format!(
                "a runtime result carries at most {} bytes of media",
                protocol::MAX_INLINE_MEDIA_BYTES
            )));
        }
        if cookie_agent_protocol::Sha256Digest::of_bytes(&bytes).as_str() != blob.sha256 {
            return Err(ToolError::execution(
                "media from the runtime does not match its digest",
            ));
        }
        let (reference, _) = artifacts.retain(session, &bytes)?;
        if reference != protocol::artifact_reference(&blob.sha256) {
            return Err(ToolError::execution(
                "the artifact store gave runtime media an unexpected reference",
            ));
        }
        retained.push(reference);
    }
    if let Some(attachment) = completion
        .result
        .all_attachments()
        .find(|attachment| !retained.contains(&attachment.reference))
    {
        return Err(ToolError::execution(format!(
            "the runtime's result references media it did not send ({})",
            attachment.reference.uri
        )));
    }
    Ok(())
}

/// The tools a protocol runtime declared, as one provider. The sync
/// metadata methods are answered from the declarations and from what the
/// runtime reports when it prepares a call.
pub(crate) struct RemoteToolProvider {
    client: RuntimeClient,
    /// The instance whose tools these are; `None` for a plugin, and for a
    /// runtime's own tools.
    instance: Option<String>,
    /// The source a runtime's own tools compose under: its ID.
    composition_source: Option<String>,
}

impl RemoteToolProvider {
    fn declared(&self) -> Option<Arc<DeclaredTools>> {
        lock(&self.client.inner.tools).get(&self.instance).cloned()
    }
}

impl RemoteToolProvider {
    /// The call the runtime prepared, which the daemon identifies from what
    /// it declares.
    fn prepared_tool(
        &self,
        tool: &str,
        call: PreparedCall,
        agent_md: bool,
    ) -> Result<PreparedTool, ToolError> {
        let serialization_key = call
            .serialization_key
            .as_deref()
            .map(|key| {
                protocol::hex_decode(key)
                    .map(PreparedSerializationKey::new)
                    .ok_or_else(|| ToolError::execution("invalid serialization key from runtime"))
            })
            .transpose()?;
        let executor = Box::new(RemoteExecutor {
            client: Arc::clone(&self.client.inner),
            prepared_id: call.prepared_id,
            tool: tool.to_owned(),
            agent_md: agent_md && matches!(tool, "read" | "edit" | "write"),
            agent_md_candidates: if agent_md && matches!(tool, "read" | "edit" | "write") {
                call.agent_md_candidates
            } else {
                Vec::new()
            },
            executed: false,
        });
        Ok(
            PreparedTool::declared(call.normalized_arguments, serialization_key, executor)?
                .with_declaration(PreparedDeclaration {
                    permission_name: call
                        .permission
                        .map(|permission| permission.as_str().to_owned()),
                    permission_resource: call.permission_resource,
                    presentation: call.presentation,
                }),
        )
    }
}

impl RemoteToolProvider {
    /// `read` of the MCP server whose report publishes `tool_name`.
    fn publisher<T>(&self, tool_name: &str, read: impl FnOnce(&McpServerReport) -> T) -> Option<T> {
        let mcp = lock(&self.client.inner.mcp);
        let servers = match self.instance.as_deref() {
            Some(instance) => mcp.instances.get(instance)?.servers.as_deref()?,
            None if self.composition_source.is_some() => mcp.runtime.as_slice(),
            None => return None,
        };
        servers
            .iter()
            .find(|server| server.tools.iter().any(|tool| tool == tool_name))
            .map(read)
    }
}

#[async_trait]
impl ToolProvider for RemoteToolProvider {
    fn provider_id(&self) -> &'static str {
        "runtime.protocol"
    }

    fn prompt_sections(&self, _ctx: &SessionToolContext) -> Result<Vec<PromptSection>, ToolError> {
        Ok(self
            .declared()
            .map(|tools| tools.prompt_sections.clone())
            .unwrap_or_default())
    }

    fn tools_for_session(&self, _ctx: &SessionToolContext) -> Result<Vec<ToolSpec>, ToolError> {
        Ok(self
            .declared()
            .map(|tools| tools.specs.clone())
            .unwrap_or_default())
    }

    fn composition_source(&self) -> Option<String> {
        self.composition_source.clone()
    }

    /// The group the runtime declared for its own tool `tool_name`.
    fn tool_group(&self, tool_name: &str) -> Option<cookie_agent_runtime_api::ToolGroup> {
        self.declared()
            .and_then(|tools| tools.groups.get(tool_name).cloned())
    }

    /// An MCP server's tool, by the instance's last MCP report, or the
    /// runtime's for its own tools.
    fn tool_source(&self, tool_name: &str) -> Option<cookie_agent_runtime_api::ProvidedToolSource> {
        self.publisher(tool_name, |server| {
            cookie_agent_runtime_api::ProvidedToolSource::Mcp {
                server: server.name.clone(),
            }
        })
    }

    fn source_summary(&self, tool_name: &str) -> Option<String> {
        self.publisher(tool_name, |server| server.instructions.clone())
            .flatten()
    }

    /// The report's `server_tools` lists every tool the server lists, and
    /// `tools` the published ones, the unfiltered entries in the same order.
    fn always_load(&self, tool_name: &str) -> bool {
        self.publisher(tool_name, |server| {
            let index = server.tools.iter().position(|tool| tool == tool_name)?;
            server
                .server_tools
                .iter()
                .filter(|tool| !tool.filtered)
                .nth(index)
                .map(|tool| tool.always_load)
        })
        .flatten()
        .unwrap_or(false)
    }

    fn get_permission_name(_tool_name: &str) -> Result<Option<&'static str>, ToolError>
    where
        Self: Sized,
    {
        Err(ToolError::execution(
            "a runtime tool's permission is declared by its runtime",
        ))
    }

    fn get_permission_resource(
        &self,
        _tool_name: &str,
        _arguments: &serde_json::Value,
    ) -> Result<(Option<&'static str>, Option<String>), ToolError> {
        Err(ToolError::execution(
            "a runtime tool's permission resource is reported when it is prepared",
        ))
    }

    fn get_display_argument(
        &self,
        _name: &str,
        _arguments: &serde_json::Value,
    ) -> Result<String, ToolError> {
        Err(ToolError::execution(
            "a runtime tool's display argument is reported when it is prepared",
        ))
    }

    fn presentation(&self, call: &ToolCall) -> PreparedPresentation {
        self.client
            .inner
            .take_presentation(call.id)
            .unwrap_or_else(|| cookie_agent_runtime_api::tool_title_only(&call.name))
    }

    async fn prepare(
        &self,
        ctx: ToolPreparationContext,
        call: ToolCall,
    ) -> Result<PreparedTool, ToolError> {
        self.prepare_parallel(ctx, vec![call])
            .await
            .pop()
            .expect("one result per call")
    }

    async fn prepare_parallel(
        &self,
        ctx: ToolPreparationContext,
        calls: Vec<ToolCall>,
    ) -> Vec<Result<PreparedTool, ToolError>> {
        self.prepare_batch(ctx, calls, false).await
    }

    async fn prepare_parallel_with_agent_md(
        &self,
        ctx: ToolPreparationContext,
        calls: Vec<ToolCall>,
    ) -> Vec<Result<PreparedTool, ToolError>> {
        self.prepare_batch(ctx, calls, true).await
    }
}

impl RemoteToolProvider {
    async fn prepare_batch(
        &self,
        ctx: ToolPreparationContext,
        calls: Vec<ToolCall>,
        allow_agent_md: bool,
    ) -> Vec<Result<PreparedTool, ToolError>> {
        let client = &self.client.inner;
        let agent_md = allow_agent_md
            && self.instance.is_some()
            && ctx.origin.runtime().is_some_and(|runtime| {
                runtime.workspace().is_some() && *runtime.capability() == CapabilityName::coding()
            })
            && client
                .protocol_version
                .get()
                .is_some_and(|version| *version >= protocol::SCOPED_AGENT_MD_SINCE);
        let mut prepared = Vec::with_capacity(calls.len());
        let turn: protocol::ToolTurn = ctx.turn_context.as_ref().into();
        for batch in calls.chunks(protocol::MAX_PREPARE_BATCH) {
            let reply: Result<PrepareResult, RpcError> = client
                .request_within(
                    method::TOOL_PREPARE,
                    &PrepareParams {
                        agent_md,
                        instance: self.instance.clone(),
                        session: ctx.session,
                        run: ctx.run,
                        turn: turn.clone(),
                        calls: batch
                            .iter()
                            .map(|call| WireToolCall {
                                id: call.id,
                                name: call.name.clone(),
                                arguments: call.arguments.clone(),
                            })
                            .collect(),
                    },
                    REQUEST_DEADLINE,
                )
                .await;
            let outcomes = match reply {
                Ok(reply) if reply.results.len() == batch.len() => reply.results,
                Ok(reply) => {
                    // Release whatever the runtime prepared before failing.
                    for outcome in reply.results {
                        if let PrepareOutcome::Prepared(call) = outcome {
                            client.peer.notify_detached(
                                method::TOOL_RELEASE,
                                &PreparedRef {
                                    prepared_id: call.prepared_id,
                                },
                            );
                        }
                    }
                    prepared.extend(batch.iter().map(|_| {
                        Err(ToolError::execution(
                            "the runtime answered a different number of calls",
                        ))
                    }));
                    continue;
                }
                Err(error) => {
                    prepared.extend(batch.iter().map(|_| Err(client.unavailable(&error))));
                    continue;
                }
            };
            for (call, outcome) in batch.iter().zip(outcomes) {
                prepared.push(match outcome {
                    PrepareOutcome::Prepared(declared) => {
                        self.prepared_tool(&call.name, declared, agent_md)
                    }
                    PrepareOutcome::Failed {
                        error,
                        presentation,
                    } => {
                        client.remember_presentation(call.id, presentation);
                        Err(error.into())
                    }
                });
            }
        }
        prepared
    }
}

/// Executes, revalidates, or releases one call the runtime prepared.
struct RemoteExecutor {
    client: Arc<ClientInner>,
    prepared_id: u64,
    /// The name the runtime knows the call's tool by.
    tool: String,
    agent_md: bool,
    agent_md_candidates: Vec<cookie_agent_protocol::SafeDisplayText>,
    executed: bool,
}

impl Drop for RemoteExecutor {
    fn drop(&mut self) {
        if !self.executed {
            self.client.peer.notify_detached(
                method::TOOL_RELEASE,
                &PreparedRef {
                    prepared_id: self.prepared_id,
                },
            );
        }
    }
}

#[async_trait]
impl PreparedExecutor for RemoteExecutor {
    fn has_scoped_agent_md(&self) -> bool {
        self.agent_md
    }

    fn agent_md_candidates(&self) -> &[cookie_agent_protocol::SafeDisplayText] {
        &self.agent_md_candidates
    }

    async fn fetch_agent_md(
        &self,
        paths: &[cookie_agent_protocol::SafeDisplayText],
    ) -> Result<AgentMdContext, ToolError> {
        if paths.is_empty()
            || paths.len() > protocol::MAX_AGENT_MD_FETCH_PATHS
            || !paths
                .iter()
                .all(|path| self.agent_md_candidates.contains(path))
        {
            return Err(ToolError::execution(
                "invalid prepared scoped instruction selection",
            ));
        }
        let reply: ContextResult = self
            .client
            .request_within(
                method::TOOL_CONTEXT,
                &protocol::ToolContextParams {
                    prepared_id: self.prepared_id,
                    paths: paths.to_vec(),
                },
                REQUEST_DEADLINE,
            )
            .await
            .map_err(|error| self.client.unavailable(&error))?;
        Ok(AgentMdContext {
            entries: reply.agent_md,
            skipped: reply.skipped,
        })
    }

    async fn revalidate(&self) -> Result<(), ToolError> {
        let outcome: Outcome = self
            .client
            .request_within(
                method::TOOL_REVALIDATE,
                &PreparedRef {
                    prepared_id: self.prepared_id,
                },
                REQUEST_DEADLINE,
            )
            .await
            .map_err(|error| self.client.unavailable(&error))?;
        outcome.into_result()
    }

    async fn execute(
        mut self: Box<Self>,
        context: ToolExecutionContext,
    ) -> Result<ToolCompletion, ToolError> {
        self.executed = true;
        let client = Arc::clone(&self.client);
        client.execute(self.prepared_id, &self.tool, context).await
    }
}

#[cfg(test)]
mod corpus_tests;
mod files;
pub(crate) use files::{FsFault, FsHttpFault};
mod net;
#[cfg(test)]
mod tests;

/// Whether a runtime's `filesystem` ID is one the daemon keeps: 1 to 128
/// bytes of printable ASCII, as a machine ID is.
fn valid_filesystem(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|byte| byte.is_ascii_graphic())
}
