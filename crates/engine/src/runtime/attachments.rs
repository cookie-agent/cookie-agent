//! Session attachments: which runtime instances a session uses, under which
//! session-unique names (`docs/site/specs/runtimes.md` section 5).

use std::{path::PathBuf, sync::Arc};

use cookie_agent_protocol::{
    AttachmentName, EventOrigin, RuntimeAttachment, RuntimeId, SessionId, SessionStatus,
};

use super::{Engine, EngineError, Event};
use crate::{
    DialInRefusal,
    runtimes::{
        RuntimeInstance, RuntimeInstanceSummary, RuntimeTemplate, RuntimeTemplateSummary,
        SourcedProvider,
    },
    session::SessionProjection,
};

/// A runtime ID reserved for one runtime dialing in, from
/// [`Engine::claim_dial_in_runtime`] until it is accepted or dropped.
pub struct DialInClaim {
    engine: Engine,
    template: Arc<crate::runtimes::DialInTemplate>,
}

impl DialInClaim {
    /// Takes the runtime that dialed in over `transport`: initializes it,
    /// makes it the runtime of the claimed ID, and reopens the instances
    /// its sessions use.
    pub async fn accept(
        self,
        transport: Box<dyn cookie_agent_protocol::Transport>,
    ) -> Result<(), DialInRefusal> {
        self.accept_on(transport, false).await
    }

    /// Accepts a runtime from a WebSocket listener serving the HTTP file
    /// relay on the same origin and base path. Offers the relay in the
    /// runtime handshake; [`Self::accept`] does not.
    pub async fn accept_with_transfer_relay(
        self,
        transport: Box<dyn cookie_agent_protocol::Transport>,
    ) -> Result<(), DialInRefusal> {
        self.accept_on(transport, true).await
    }

    async fn accept_on(
        self,
        transport: Box<dyn cookie_agent_protocol::Transport>,
        transfer_relay: bool,
    ) -> Result<(), DialInRefusal> {
        let inner = &self.engine.inner;
        let runtime_id = crate::runtimes::RuntimeTemplate::runtime_id(self.template.as_ref());
        let settings = crate::runtimes::runtime_settings(&inner.config.load(), runtime_id);
        let client = self
            .template
            .connect(
                cookie_agent_runtime_api::RuntimeConnection::new(transport),
                &settings,
                Some(Arc::clone(&inner.mcp_hub)),
                transfer_relay,
            )
            .await
            .map_err(|reason| {
                let refusal = DialInRefusal::Initialize(runtime_id.to_owned(), reason);
                self.template.refused(&refusal);
                refusal
            })?;
        inner.runtimes.watch_connection(&self.template, &client);
        inner.runtimes.revive(runtime_id);
        Ok(())
    }
}

impl Drop for DialInClaim {
    fn drop(&mut self) {
        self.template.release();
    }
}

/// One capability a new session attaches.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionRuntimeRequest {
    pub runtime_id: String,
    /// The runtime's only capability when `None`.
    pub capability: Option<String>,
    /// Required exactly when the capability takes a workspace, unless the
    /// runtime has a default one.
    pub workspace: Option<PathBuf>,
}

/// Where a new session works and the runtimes it attaches.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionRuntimes {
    /// Runtimes besides `global`, in order; `None` attaches `local`'s
    /// `coding` capability at `cwd`.
    pub runtimes: Option<Vec<SessionRuntimeRequest>>,
    /// Whether the session attaches the global runtime.
    pub global: bool,
    /// The client's directory: the session's cwd identity and the default
    /// `coding` workspace. The daemon's own directory when `None`.
    pub cwd: Option<PathBuf>,
}

impl Default for SessionRuntimes {
    fn default() -> Self {
        Self {
            runtimes: None,
            global: true,
            cwd: None,
        }
    }
}

/// The name a session attaches an instance under: the name the instance
/// reports, suffixed with `_2`, `_3`, ... while the session already has an
/// attachment of that name.
pub(crate) fn allocate_attachment_name(
    existing: &[RuntimeAttachment],
    reported: &str,
) -> Result<AttachmentName, EngineError> {
    let taken = |name: &str| {
        existing
            .iter()
            .any(|attachment| attachment.name.as_str() == name)
    };
    let invalid = |name: &str| EngineError::Runtime(format!("invalid attachment name `{name}`"));
    if !taken(reported) {
        return AttachmentName::new(reported).map_err(|_| invalid(reported));
    }
    (2..=existing.len() + 1)
        .map(|suffix| format!("{reported}_{suffix}"))
        .find(|candidate| !taken(candidate))
        .ok_or_else(|| invalid(reported))
        .and_then(|name| AttachmentName::new(name.as_str()).map_err(|_| invalid(&name)))
}

/// Whether `attachment` refers to `instance`.
fn refers_to(attachment: &RuntimeAttachment, instance: &RuntimeInstance) -> bool {
    attachment.runtime_id.as_str() == instance.info().id()
        && &attachment.capability == instance.info().capability()
        && attachment.workspace.as_deref().map(std::path::Path::new)
            == instance
                .info()
                .workspace()
                .map(|workspace| workspace.root())
}

/// `instance` added to `attachments` under its reported name. Attaching one
/// instance twice is an error.
pub(crate) fn push_instance(
    attachments: &mut Vec<RuntimeAttachment>,
    instance: &RuntimeInstance,
) -> Result<RuntimeAttachment, EngineError> {
    if let Some(existing) = attachments
        .iter()
        .find(|attachment| refers_to(attachment, instance))
    {
        return Err(EngineError::Runtime(format!(
            "capability `{}` of runtime `{}` is already attached as `{}`",
            instance.info().capability(),
            instance.info().id(),
            existing.name
        )));
    }
    let name = allocate_attachment_name(attachments, instance.info().attachment_name())?;
    let attachment = instance.attachment(name)?;
    attachments.push(attachment.clone());
    Ok(attachment)
}

/// The events a new session's creation writes for `attachments`.
pub(crate) fn initial_attachment_events(attachments: &[RuntimeAttachment]) -> Vec<Event> {
    attachments.iter().map(attached_event).collect()
}

pub(crate) fn attached_event(attachment: &RuntimeAttachment) -> Event {
    Event::RuntimeAttached {
        name: attachment.name.clone(),
        runtime_id: attachment.runtime_id.clone(),
        capability: attachment.capability.clone(),
        kind: attachment.kind.clone(),
        workspace: attachment.workspace.clone(),
    }
}

impl Engine {
    /// What a new session attaches by default: `global`, then `local`.
    pub(crate) fn default_attachments(&self) -> Vec<RuntimeAttachment> {
        let mut attachments = Vec::with_capacity(2);
        for instance in [self.inner.runtimes.global(), self.inner.runtimes.local()] {
            push_instance(&mut attachments, instance).expect("built-in runtimes attach");
        }
        attachments
    }

    /// The session's attachments in attach order.
    pub(crate) fn attachments_of(&self, projection: &SessionProjection) -> Vec<RuntimeAttachment> {
        projection.runtime_attachments.attachments().to_vec()
    }

    /// The runtimes `session` is attached to, in attach order.
    pub fn session_runtimes(
        &self,
        session: SessionId,
    ) -> Result<Vec<RuntimeAttachment>, EngineError> {
        Ok(self.attachments_of(&*self.inner.store.get(session)?))
    }

    /// The tool sources of a session with `attachments`: the base layer, then
    /// each attachment's running instance, and after the first attachment of
    /// a runtime that has tools of its own (its runtime-scoped MCP servers')
    /// those, once per runtime however many of its workspaces the session
    /// attaches. They compose under the runtime's ID and run without a
    /// workspace. An attachment whose instance is not running contributes
    /// nothing.
    ///
    /// `root` is the root session of the tree whose session has
    /// `attachments`, which picks the process of a per-session runtime.
    pub(crate) fn tool_sources_for(
        &self,
        root: SessionId,
        attachments: &[RuntimeAttachment],
    ) -> Vec<SourcedProvider> {
        let mut sources = self
            .inner
            .runtimes
            .base_providers()
            .into_iter()
            .map(|provider| SourcedProvider {
                attachment: None,
                generation: 0,
                origin: crate::ToolOrigin::Base,
                provider,
            })
            .collect::<Vec<_>>();
        let mut shared_runtimes = std::collections::HashSet::new();
        for attachment in attachments {
            let Some(instance) = self.inner.runtimes.instance(root, attachment) else {
                continue;
            };
            // What it offers, for when it is not running (session tool
            // groups spec, section 4.4).
            self.remember_instance(&instance);
            let origin = instance.origin();
            let (generation, providers) = instance.sources();
            sources.extend(providers.into_iter().map(|provider| SourcedProvider {
                attachment: Some(attachment.name.clone()),
                generation,
                origin: origin.clone(),
                provider,
            }));
            if let Some((generation, shared)) = instance.shared_source()
                && shared_runtimes.insert(attachment.runtime_id.clone())
            {
                sources.push(SourcedProvider {
                    attachment: Some(attachment.name.clone()),
                    generation,
                    origin: crate::ToolOrigin::Runtime(shared.info),
                    provider: shared.provider,
                });
            }
        }
        sources
    }

    /// Whether a runtime instance `session` is attached to, other than the
    /// global runtime, is not up, so contributes no tools: one that failed
    /// to start, or a machine that is not connected.
    pub(crate) fn has_unavailable_attachment(&self, session: SessionId) -> bool {
        let root = self.root_session_of(session);
        self.session_runtimes(session)
            .unwrap_or_default()
            .iter()
            .any(|attachment| {
                attachment.runtime_id.as_str() != RuntimeId::GLOBAL
                    && self.inner.runtimes.instance(root, attachment).is_none()
            })
    }

    /// The tool sources of `session` (see [`Self::tool_sources_for`]).
    pub(crate) fn session_tool_sources(
        &self,
        session: SessionId,
    ) -> Result<Vec<SourcedProvider>, EngineError> {
        Ok(self.tool_sources_for(
            self.root_session_of(session),
            &self.session_runtimes(session)?,
        ))
    }

    /// The instance of `capability` of `runtime_id` at `workspace` that a
    /// session is about to attach, as creating a session, attaching a
    /// runtime, and delegating with capabilities do: opened when it is not
    /// running, and never over a runtime that is not online (see
    /// `RuntimeRegistry::ensure`). A dial-in runtime this daemon has not
    /// seen since it started, but remembers, is refused as not connected,
    /// with when it was last seen.
    ///
    /// `root` is the root session of the tree the instance is for, which a
    /// per-session runtime needs (`docs/site/specs/temporary-runtimes.md`).
    pub(crate) async fn ensure_runtime(
        &self,
        runtime_id: &str,
        capability: Option<&str>,
        workspace: Option<&std::path::Path>,
        root: Option<SessionId>,
    ) -> Result<Arc<RuntimeInstance>, EngineError> {
        if let Some(offline) = self.remembered_offline(runtime_id) {
            return Err(EngineError::Runtime(offline));
        }
        self.inner
            .runtimes
            .ensure(runtime_id, capability, workspace, root)
            .await
    }

    /// Why dial-in runtime `runtime_id` cannot be used, when this daemon
    /// has not seen it connect since it started but remembers it: it is
    /// not connected, last seen when its record says.
    pub(crate) fn remembered_offline(&self, runtime_id: &str) -> Option<String> {
        if self.inner.runtimes.knows(runtime_id) {
            return None;
        }
        let record = self
            .inner
            .machines
            .record(&RuntimeId::new(runtime_id).ok()?)?;
        (record.kind == crate::machines::RecordKind::DialIn)
            .then(|| crate::runtimes::not_connected(runtime_id, Some(record.last_seen)))
    }

    /// The attachments a new session gets for `runtimes`, starting the
    /// instances that are not running.
    ///
    /// `acp`: the session runs the ACP agent these runtimes offer, on the
    /// runtime chosen for it when one is (attached here when no request
    /// names it), else the first that offers it. Its machine is exempt from
    /// the one-attachment-per-tool-and-machine rule, since the agent takes
    /// that machine's other workspaces as additional directories
    /// (`docs/site/specs/acp-several-runtimes.md` section 3.5).
    ///
    /// `root` is the root session of the tree the new session joins, its
    /// own ID for a root, which a per-session runtime starts for.
    pub(crate) async fn resolve_session_runtimes(
        &self,
        root: SessionId,
        runtimes: &SessionRuntimes,
        acp: Option<(
            crate::runtime_snapshot::AcpOffers,
            Option<cookie_agent_protocol::RuntimeId>,
        )>,
    ) -> Result<Vec<RuntimeAttachment>, EngineError> {
        let mut attachments = Vec::new();
        if runtimes.global {
            push_instance(&mut attachments, self.inner.runtimes.global())?;
        }
        match &runtimes.runtimes {
            None => match &runtimes.cwd {
                Some(cwd) => {
                    let instance = self
                        .ensure_runtime(
                            RuntimeId::LOCAL,
                            Some(cookie_agent_protocol::CapabilityName::CODING),
                            Some(cwd),
                            Some(root),
                        )
                        .await?;
                    push_instance(&mut attachments, &instance)?;
                }
                None => {
                    push_instance(&mut attachments, self.inner.runtimes.local())?;
                }
            },
            Some(requests) => {
                // The session does not exist yet; tool lists do not depend
                // on which session asks.
                let context =
                    cookie_agent_runtime_api::SessionToolContext::new(SessionId::new_v7());
                for request in requests {
                    let instance = self
                        .ensure_runtime(
                            &request.runtime_id,
                            request.capability.as_deref(),
                            request.workspace.as_deref(),
                            Some(root),
                        )
                        .await?;
                    if !self.on_acp_host_machine(&attachments, &instance, acp.as_ref()) {
                        self.refuse_overlap_with(root, &attachments, &instance, &context)?;
                    }
                    push_instance(&mut attachments, &instance)?;
                }
            }
        }
        // A runtime chosen to run the agent is attached when nothing
        // above attached it, at its home.
        if let Some((_, Some(chosen))) = &acp
            && !attachments
                .iter()
                .any(|attachment| &attachment.runtime_id == chosen)
        {
            let home = self.runtime_home(chosen.as_str()).map(PathBuf::from);
            let instance = self
                .ensure_runtime(chosen.as_str(), None, home.as_deref(), Some(root))
                .await?;
            push_instance(&mut attachments, &instance)?;
        }
        Ok(attachments)
    }

    /// Whether `instance` is on the machine of the runtime that runs the
    /// session's ACP agent, `acp` (its offers and the runtime chosen for
    /// it), among `existing`: the chosen runtime, else the first attached
    /// that offers it, else `instance` itself when it offers it.
    fn on_acp_host_machine(
        &self,
        existing: &[RuntimeAttachment],
        instance: &Arc<crate::runtimes::RuntimeInstance>,
        acp: Option<&(
            crate::runtime_snapshot::AcpOffers,
            Option<cookie_agent_protocol::RuntimeId>,
        )>,
    ) -> bool {
        let Some((offers, chosen)) = acp else {
            return false;
        };
        let offered = offers.runtimes();
        let runtime_id = instance.info().id();
        let host = chosen.clone().or_else(|| {
            existing
                .iter()
                .map(|attachment| attachment.runtime_id.clone())
                .find(|runtime| offered.contains(runtime))
        });
        let host = match host {
            Some(host) => host,
            None if offered.iter().any(|runtime| runtime.as_str() == runtime_id) => return true,
            None => return false,
        };
        if host.as_str() == runtime_id {
            return true;
        }
        match (
            self.runtime_machine(host.as_str()),
            self.runtime_machine(runtime_id),
        ) {
            (Some(host), Some(machine)) => host == machine,
            _ => false,
        }
    }

    /// Whether attaching `instance` to `session` lands on the machine of
    /// the runtime that runs its ACP agent, which is exempt from the
    /// one-attachment-per-tool-and-machine rule.
    pub(crate) fn attaches_on_acp_host_machine(
        &self,
        session: SessionId,
        existing: &[RuntimeAttachment],
        instance: &Arc<crate::runtimes::RuntimeInstance>,
    ) -> Result<bool, EngineError> {
        let Some(offers) = self.session_acp_offers(session)? else {
            return Ok(false);
        };
        let (recorded, chosen) = self.acp_host_hints(session, &offers.id)?;
        let attached = existing
            .iter()
            .map(|attachment| attachment.runtime_id.clone())
            .collect::<Vec<_>>();
        let host = recorded
            .filter(|recorded| attached.contains(recorded))
            .or(chosen);
        Ok(self.on_acp_host_machine(existing, instance, Some(&(offers, host))))
    }

    /// Makes sure every instance `session` is attached to that `wanted`
    /// keeps is running, as when the session is opened in a daemon that has
    /// not started them. Returns the attachments that could not be started.
    async fn ensure_session_runtimes_where(
        &self,
        session: SessionId,
        wanted: impl Fn(&RuntimeAttachment) -> bool,
    ) -> Result<Vec<(AttachmentName, EngineError)>, EngineError> {
        let mut failures = Vec::new();
        let root = self.root_session_of(session);
        for attachment in self.session_runtimes(session)? {
            if !wanted(&attachment) {
                continue;
            }
            if let Err(error) = self
                .inner
                .runtimes
                .ensure_attachment(root, &attachment)
                .await
            {
                failures.push((attachment.name, error));
            }
        }
        Ok(failures)
    }

    /// Connects what `session` uses, as when it is created or opened: every
    /// attached instance is started, except on a runtime a client
    /// disconnected, and every MCP server of an attached instance whose last
    /// connection attempt failed is retried. The next run waits for those
    /// attempts to finish; failures reach clients viewing the session
    /// through the failure broadcasts.
    ///
    /// A per-session runtime is left for its first use, a run or an
    /// attachment: opening a session does not start its process
    /// (`docs/site/specs/temporary-runtimes.md` section 4).
    pub(crate) async fn connect_session(&self, session: SessionId) {
        let result = self
            .ensure_session_runtimes_where(session, |attachment| {
                let runtime_id = attachment.runtime_id.as_str();
                !self.inner.runtimes.is_parked(runtime_id)
                    && !self.inner.runtimes.is_per_session(runtime_id)
            })
            .await;
        Self::log_session_runtimes(session, result);
        let root = self.root_session_of(session);
        for attachment in self.session_runtimes(session).unwrap_or_default() {
            if attachment.runtime_id.as_str() == RuntimeId::GLOBAL {
                self.retry_global_mcp();
            } else if let Some(connection) = self
                .inner
                .runtimes
                .instance(root, &attachment)
                .and_then(|instance| instance.connection())
            {
                connection.retry_failed_mcp();
            }
        }
        self.refresh_mcp_wanted();
    }

    /// Waits until the MCP servers of `session`'s attached runtime instances
    /// have finished the connection attempts [`Self::connect_session`]
    /// started, so a run's tool list is not built from a partial snapshot.
    pub(crate) async fn await_session_mcp(&self, session: SessionId) {
        let root = self.root_session_of(session);
        for attachment in self.session_runtimes(session).unwrap_or_default() {
            if let Some(connection) = self
                .inner
                .runtimes
                .instance(root, &attachment)
                .and_then(|instance| instance.connection())
            {
                connection.mcp_settled().await;
            }
        }
    }

    /// Reconnects the failed MCP servers of `session`'s attachments that a
    /// tool it loaded comes from, and waits for the attempts (deferred tools
    /// in cookie, section 11), so a loaded tool does not leave the request
    /// for a server that would come back. Servers nobody loaded from are
    /// left to the session's own retries.
    ///
    /// The attempts run together, and each server's go through
    /// [`LoadedMcpRetries`]: one at a time whoever asks, and at most one per
    /// [`LOADED_MCP_RETRY_INTERVAL`], so a dead server costs a step one
    /// attempt now and then rather than one on every step of every session.
    pub(crate) async fn reconnect_loaded_mcp(&self, session: SessionId) {
        let Ok(stored) = self.inner.store.get(session) else {
            return;
        };
        let fold = stored.log.deferral();
        drop(stored);
        // A loaded tool is announced under its server's name.
        let servers = fold
            .announced
            .iter()
            .filter(|(_, group)| group.tools.iter().any(|tool| fold.loaded.contains(tool)))
            .map(|(name, _)| name.as_str())
            .collect::<std::collections::HashSet<_>>();
        if servers.is_empty() {
            return;
        }
        let retries = &self.inner.loaded_mcp_retries;
        let root = self.root_session_of(session);
        let mut attempts = Vec::<futures_util::future::BoxFuture<'_, ()>>::new();
        for attachment in self.session_runtimes(session).unwrap_or_default() {
            if attachment.runtime_id.as_str() == RuntimeId::GLOBAL {
                for status in self.inner.mcp.statuses() {
                    if status.state == crate::McpServerState::Failed
                        && servers.contains(status.server.as_str())
                    {
                        let key = LoadedMcpKey {
                            instance: None,
                            server: status.server.clone(),
                        };
                        attempts.push(Box::pin(retries.attempt(key, async move {
                            let _ = self.inner.mcp.reconnect_server(&status.server).await;
                        })));
                    }
                }
            } else if let Some(connection) = self
                .inner
                .runtimes
                .instance(root, &attachment)
                .and_then(|instance| instance.connection())
            {
                for server in connection.mcp_servers() {
                    if server.report.state
                        == cookie_agent_runtime_api::protocol::McpServerState::Failed
                        && servers.contains(server.report.name.as_str())
                    {
                        let key = LoadedMcpKey {
                            instance: Some((
                                attachment.runtime_id.to_string(),
                                attachment.capability.to_string(),
                                attachment.workspace.clone(),
                            )),
                            server: server.report.name.clone(),
                        };
                        let connection = connection.clone();
                        attempts.push(Box::pin(retries.attempt(key, async move {
                            let _ = connection.reconnect_mcp(&server.report.name).await;
                        })));
                    }
                }
            }
        }
        futures_util::future::join_all(attempts).await;
    }

    /// Retries the global runtime's failed MCP servers (see
    /// [`Self::connect_session`]).
    fn retry_global_mcp(&self) {
        if let Some(runtime) = &self.inner.runtime {
            self.inner.mcp.retry_failed(runtime);
        }
    }

    fn log_session_runtimes(
        session: SessionId,
        result: Result<Vec<(AttachmentName, EngineError)>, EngineError>,
    ) {
        match result {
            Ok(failures) => {
                for (name, error) in failures {
                    eprintln!(
                        "cookie-agent: session {session}: runtime `{name}` is unavailable: {error}"
                    );
                }
            }
            Err(error) => {
                eprintln!("cookie-agent: session {session}: runtimes not checked: {error}");
            }
        }
    }

    /// Attaches `capability` of `runtime_id` (its only capability when
    /// `None`; at `workspace`, when the capability takes one) to `session`,
    /// opening the instance when needed. Rejected while the session has an
    /// active run; a failed start records nothing.
    pub async fn attach_runtime(
        &self,
        session: SessionId,
        runtime_id: &str,
        capability: Option<&str>,
        workspace: Option<PathBuf>,
        origin: EventOrigin,
    ) -> Result<RuntimeAttachment, EngineError> {
        self.ensure_session_owned(session)?;
        if self.inner.store.get(session)?.status == SessionStatus::Running {
            return Err(EngineError::SessionRunning(session));
        }
        let instance = self
            .ensure_runtime(
                runtime_id,
                capability,
                workspace.as_deref(),
                Some(self.root_session_of(session)),
            )
            .await?;
        if runtime_id == RuntimeId::GLOBAL {
            self.retry_global_mcp();
        } else if let Some(connection) = instance.connection() {
            connection.retry_failed_mcp();
        }
        let attachment = self
            .on_actor(session, move |engine| {
                let projection = engine.inner.store.get(session)?;
                if projection.status == SessionStatus::Running {
                    return Err(EngineError::SessionRunning(session));
                }
                let mut attachments = engine.attachments_of(&projection);
                if !engine.attaches_on_acp_host_machine(session, &attachments, &instance)? {
                    engine.refuse_overlap_with(
                        engine.root_session_of(session),
                        &attachments,
                        &instance,
                        &cookie_agent_runtime_api::SessionToolContext::new(session),
                    )?;
                }
                let attachment = push_instance(&mut attachments, &instance)?;
                engine.append_direct(session, None, origin, attached_event(&attachment))?;
                Ok(attachment)
            })
            .await?;
        self.announce_tool_changes(session).await;
        Ok(attachment)
    }

    /// The names of `session`'s machines now.
    pub(crate) fn machine_names(
        &self,
        session: SessionId,
    ) -> Vec<cookie_agent_protocol::MachineName> {
        self.session_machines(session)
            .into_iter()
            .map(|(machine, _)| machine)
            .collect()
    }

    /// Removes the attachment `name` from `session`. Rejected while the
    /// session has an active run.
    pub async fn detach_runtime(
        &self,
        session: SessionId,
        name: AttachmentName,
        origin: EventOrigin,
    ) -> Result<(), EngineError> {
        self.ensure_session_owned(session)?;
        self.on_actor(session, move |engine| {
            let projection = engine.inner.store.get(session)?;
            if projection.status == SessionStatus::Running {
                return Err(EngineError::SessionRunning(session));
            }
            let Some(attachment) = engine
                .attachments_of(&projection)
                .into_iter()
                .find(|attachment| attachment.name == name)
            else {
                return Err(EngineError::Runtime(format!(
                    "session has no runtime attached as `{name}`"
                )));
            };
            engine.refuse_detaching_acp_host(session, &attachment)?;
            engine.append_direct(session, None, origin, Event::RuntimeDetached { name })?;
            engine.forget_detached_acp_choice(session, &attachment)?;
            Ok(())
        })
        .await?;
        self.announce_tool_changes(session).await;
        Ok(())
    }

    /// Refuses detaching `attachment` from `session` when it is the last
    /// attachment of the runtime its ACP agent started on: the agent never
    /// moves (`docs/site/specs/acp-several-runtimes.md` section 3.3).
    pub(crate) fn refuse_detaching_acp_host(
        &self,
        session: SessionId,
        attachment: &RuntimeAttachment,
    ) -> Result<(), EngineError> {
        let Some(offers) = self.session_acp_offers(session)? else {
            return Ok(());
        };
        let (Some(host), _) = self.acp_host_hints(session, &offers.id)? else {
            return Ok(());
        };
        if attachment.runtime_id != host {
            return Ok(());
        }
        let projection = self.inner.store.get(session)?;
        let remaining = self
            .attachments_of(&projection)
            .into_iter()
            .any(|other| other.runtime_id == host && other.name != attachment.name);
        if remaining {
            return Ok(());
        }
        Err(EngineError::Runtime(format!(
            "runtime `{host}` runs `{agent}` for this session, so it cannot be detached; start a \
             new session to run `{agent}` elsewhere",
            agent = offers.id
        )))
    }

    /// Drops the session's choice of runtime for its ACP agent when
    /// `attachment`, just detached, was that runtime's last: before the
    /// agent starts the choice is free, and the next run takes the first
    /// attached runtime that offers it.
    pub(crate) fn forget_detached_acp_choice(
        &self,
        session: SessionId,
        attachment: &RuntimeAttachment,
    ) -> Result<(), EngineError> {
        let projection = self.inner.store.get(session)?;
        if self
            .attachments_of(&projection)
            .iter()
            .any(|other| other.runtime_id == attachment.runtime_id)
        {
            return Ok(());
        }
        let mut selection = self.session_model_selection(session)?;
        if selection.acp_runtime.as_ref() != Some(&attachment.runtime_id) {
            return Ok(());
        }
        selection.acp_runtime = None;
        self.inner
            .store
            .update_settings(session, |settings| match &mut settings.model {
                Some(model) => model.selection = selection,
                None => {
                    settings.model = Some(cookie_agent_protocol::SessionModelSettings {
                        selection,
                        choice: None,
                        settled_fallback: false,
                    });
                }
            })?;
        Ok(())
    }

    /// Registers a runtime template so sessions can attach it. The engine
    /// registers the built-in `global` and `local` templates and the
    /// configured `[runtimes.<id>]` ones; embedding hosts and tests may add
    /// in-process ones.
    pub fn register_runtime_template(
        &self,
        template: Arc<dyn RuntimeTemplate>,
    ) -> Result<(), EngineError> {
        self.inner.runtimes.register_template(template)
    }

    /// Reserves `runtime_id` for a runtime dialing in, before its
    /// connection is accepted, so a refusal can be answered while the
    /// request is still plain HTTP. A malformed or reserved ID, one the
    /// daemon configures, and one whose runtime is connected or being
    /// accepted are refused.
    pub fn claim_dial_in_runtime(&self, runtime_id: &str) -> Result<DialInClaim, DialInRefusal> {
        let template = self.inner.runtimes.dial_in_template(runtime_id)?;
        template.claim()?;
        Ok(DialInClaim {
            engine: self.clone(),
            template,
        })
    }

    /// How dial-in runtime `runtime_id`'s connections went since the daemon
    /// started; `None` for another runtime, or one with no connection or
    /// refusal yet.
    #[must_use]
    pub fn runtime_connection_history(
        &self,
        runtime_id: &str,
    ) -> Option<cookie_agent_protocol::ConnectionHistory> {
        self.inner
            .runtimes
            .known_dial_in(runtime_id)?
            .connection_history()
    }

    /// Claims `runtime_id` ([`Self::claim_dial_in_runtime`]) and accepts
    /// the runtime that dialed in over `transport` ([`DialInClaim::accept`]).
    pub async fn accept_dial_in_runtime(
        &self,
        runtime_id: &str,
        transport: Box<dyn cookie_agent_protocol::Transport>,
    ) -> Result<(), DialInRefusal> {
        self.claim_dial_in_runtime(runtime_id)?
            .accept(transport)
            .await
    }

    /// Every registered runtime template.
    #[must_use]
    pub fn runtime_templates(&self) -> Vec<RuntimeTemplateSummary> {
        self.inner.runtimes.templates()
    }

    /// Every runtime instance this daemon has started or is starting.
    #[must_use]
    pub fn runtime_instances(&self) -> Vec<RuntimeInstanceSummary> {
        self.inner.runtimes.instances()
    }

    /// Retries the instance of `capability` of `runtime_id` (its only
    /// capability when `None`; at `workspace`, when the capability takes
    /// one) now, as `runtime.reconnect` and the `/runtime`
    /// panel do: a failed instance starts again under a new generation, one
    /// that is not running starts, and a ready or reconnecting one is left as
    /// it is. Retrying an instance also retries the failed MCP servers it
    /// hosts. Returns the instance afterwards.
    pub async fn reconnect_runtime(
        &self,
        runtime_id: &str,
        capability: Option<&str>,
        workspace: Option<PathBuf>,
    ) -> Result<RuntimeInstanceSummary, EngineError> {
        let instance = self
            .ensure_runtime(runtime_id, capability, workspace.as_deref(), None)
            .await?;
        if runtime_id == RuntimeId::GLOBAL {
            self.retry_global_mcp();
        } else if let Some(connection) = instance.connection() {
            connection.retry_failed_mcp();
        }
        self.inner
            .runtimes
            .summary(&instance)
            .ok_or_else(|| EngineError::Runtime(format!("runtime `{runtime_id}` stopped")))
    }

    /// Connects template runtime `runtime_id` without opening an instance
    /// (`runtime.connect`), to try that it starts. A connected runtime is
    /// left as it is; the error says why it did not connect.
    pub async fn connect_runtime(&self, runtime_id: &str) -> Result<(), EngineError> {
        self.inner.runtimes.connect(runtime_id).await
    }

    /// Disconnects template runtime `runtime_id` (`runtime.disconnect`):
    /// its instances stop, and opening a session leaves it down until a
    /// run, attachment, new session, or delegation uses it. Refused while
    /// it is busy ([`Self::runtime_activity`]).
    ///
    /// A per-session runtime stops the process of `session`'s tree, refused
    /// while that one is busy, or without `session` every process nothing
    /// uses (`docs/site/specs/temporary-runtimes.md` section 7).
    pub async fn disconnect_runtime(
        &self,
        runtime_id: &str,
        session: Option<SessionId>,
    ) -> Result<(), EngineError> {
        if self.inner.runtimes.is_per_session(runtime_id) {
            let busy = self.busy_processes();
            let owners = match session {
                Some(session) => {
                    let root = self.root_session_of(session);
                    if busy.contains(&(runtime_id.to_owned(), Some(root))) {
                        return Err(EngineError::Runtime(format!(
                            "runtime `{runtime_id}` of session {root} is in use; disconnect it \
                             once its runs and background calls end"
                        )));
                    }
                    vec![Some(root)]
                }
                None => self
                    .inner
                    .runtimes
                    .idle_owners(runtime_id)
                    .into_iter()
                    .filter(|owner| !busy.contains(&(runtime_id.to_owned(), *owner)))
                    .collect(),
            };
            for owner in owners {
                let connections = self.inner.runtimes.stop_owner(runtime_id, owner);
                futures_util::future::join_all(
                    connections
                        .iter()
                        .map(crate::runtimes::RuntimeClient::shutdown),
                )
                .await;
            }
            return Ok(());
        }
        if session.is_some() {
            return Err(EngineError::Runtime(format!(
                "runtime `{runtime_id}` is one process every session shares; disconnect it \
                 without a session"
            )));
        }
        let activity = self
            .runtime_activity()
            .remove(runtime_id)
            .unwrap_or_default();
        if !activity.is_idle() {
            return Err(EngineError::Runtime(format!(
                "runtime `{runtime_id}` is in use ({activity}); disconnect it once they end"
            )));
        }
        let connections = self.inner.runtimes.disconnect(runtime_id)?;
        futures_util::future::join_all(
            connections
                .iter()
                .map(crate::runtimes::RuntimeClient::shutdown),
        )
        .await;
        Ok(())
    }

    /// What keeps each runtime busy, by runtime ID; a runtime nothing uses
    /// is left out, and so are the built-in `global` and `local`, which are
    /// never disconnected and which nearly every run uses. A run counts
    /// against every runtime its session attaches (an ACP agent runs on one
    /// of them), and a background call against the runtime it executes on.
    #[must_use]
    pub fn runtime_activity(&self) -> std::collections::BTreeMap<String, crate::RuntimeActivity> {
        let sessions = self
            .inner
            .sessions
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .map(|run| run.session)
            .collect::<Vec<_>>();
        let mut activity = std::collections::BTreeMap::<String, crate::RuntimeActivity>::new();
        for session in sessions {
            let mut runtimes = self
                .session_runtimes(session)
                .unwrap_or_default()
                .into_iter()
                .map(|attachment| attachment.runtime_id.as_str().to_owned())
                .collect::<Vec<_>>();
            runtimes.sort_unstable();
            runtimes.dedup();
            for runtime in runtimes {
                activity.entry(runtime).or_default().active_runs += 1;
            }
        }
        for runtime in self
            .inner
            .background
            .pending_runtimes()
            .into_iter()
            .chain(self.acp_background_runtimes())
        {
            activity.entry(runtime).or_default().background_calls += 1;
        }
        activity.retain(|runtime, _| {
            runtime != cookie_agent_protocol::RuntimeId::GLOBAL
                && runtime != cookie_agent_protocol::RuntimeId::LOCAL
        });
        activity
    }

    /// Signals whenever a run starts or ends or a background call changes,
    /// which may change [`Self::runtime_activity`]; bursts coalesce.
    #[must_use]
    pub fn subscribe_runtime_activity(&self) -> tokio::sync::watch::Receiver<()> {
        let (sender, receiver) = tokio::sync::watch::channel(());
        let mut runs = self.inner.sessions.active.subscribe_changed();
        let mut background = self.subscribe_background_changes();
        let task = async move {
            loop {
                tokio::select! {
                    () = sender.closed() => return,
                    changed = runs.changed() => if changed.is_err() { return },
                    changed = background.recv() => match changed {
                        Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                    },
                }
                sender.send_replace(());
            }
        };
        match &self.inner.runtime {
            Some(runtime) => drop(runtime.spawn(task)),
            None => drop(tokio::spawn(task)),
        }
        receiver
    }

    /// Runtime instances that failed to start, as they happen.
    #[must_use]
    pub fn subscribe_runtime_failures(
        &self,
    ) -> tokio::sync::broadcast::Receiver<crate::RuntimeFailure> {
        self.inner.runtimes.subscribe_failures()
    }

    /// MCP servers of any runtime that failed to connect, or dropped and did
    /// not reconnect, as they happen.
    #[must_use]
    pub fn subscribe_mcp_failures(
        &self,
    ) -> tokio::sync::broadcast::Receiver<crate::McpServerFailure> {
        self.inner.mcp_hub.subscribe_failures()
    }

    /// Signals every runtime template or instance status change.
    #[must_use]
    pub fn subscribe_runtime_instance_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.inner.runtimes.subscribe()
    }
}

/// The least time between two reconnects of one failed MCP server that
/// [`Engine::reconnect_loaded_mcp`] makes.
pub(crate) const LOADED_MCP_RETRY_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(30);

/// A server [`LoadedMcpRetries`] reconnects: the global runtime's, or one
/// of a runtime instance's, by its runtime, capability, and workspace,
/// whichever sessions attach it.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct LoadedMcpKey {
    pub(crate) instance: Option<(String, String, Option<String>)>,
    pub(crate) server: String,
}

/// The reconnects of failed MCP servers that loaded tools come from, by
/// server: one in flight at a time, the callers that come while it is
/// sharing it, and none sooner than [`LOADED_MCP_RETRY_INTERVAL`] after the
/// one before.
#[derive(Default)]
pub(crate) struct LoadedMcpRetries {
    /// When each server's latest attempt started.
    servers: std::sync::Mutex<
        std::collections::HashMap<
            LoadedMcpKey,
            Arc<tokio::sync::Mutex<Option<tokio::time::Instant>>>,
        >,
    >,
}

impl LoadedMcpRetries {
    /// Runs `attempt` for `key` unless one started within the interval; a
    /// caller that comes while one runs waits for it and makes none.
    pub(crate) async fn attempt(
        &self,
        key: LoadedMcpKey,
        attempt: impl std::future::Future<Output = ()>,
    ) {
        let slot = Arc::clone(
            self.servers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .entry(key)
                .or_default(),
        );
        let mut started = slot.lock().await;
        if started.is_some_and(|started| started.elapsed() < LOADED_MCP_RETRY_INTERVAL) {
            return;
        }
        *started = Some(tokio::time::Instant::now());
        attempt.await;
    }
}

#[cfg(test)]
mod tests {
    use cookie_agent_protocol::{AttachmentName, RuntimeAttachment, RuntimeId, RuntimeKind};

    use super::allocate_attachment_name;

    fn attachment(name: &str) -> RuntimeAttachment {
        RuntimeAttachment {
            name: AttachmentName::new(name).unwrap(),
            runtime_id: RuntimeId::new("labpc").unwrap(),
            capability: cookie_agent_protocol::CapabilityName::coding(),
            kind: RuntimeKind::coding(),
            workspace: Some("/srv/api".into()),
        }
    }

    #[test]
    fn a_clashing_attachment_name_gets_the_next_free_suffix() {
        assert_eq!(
            allocate_attachment_name(&[], "labpc_api").unwrap().as_str(),
            "labpc_api"
        );
        assert_eq!(
            allocate_attachment_name(&[attachment("labpc_api")], "labpc_api")
                .unwrap()
                .as_str(),
            "labpc_api_2"
        );
        assert_eq!(
            allocate_attachment_name(
                &[attachment("labpc_api"), attachment("labpc_api_2")],
                "labpc_api"
            )
            .unwrap()
            .as_str(),
            "labpc_api_3"
        );
        assert_eq!(
            allocate_attachment_name(&[attachment("labpc_api_2")], "labpc_api")
                .unwrap()
                .as_str(),
            "labpc_api"
        );
    }
}

#[cfg(test)]
mod loaded_mcp_tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    fn key(server: &str) -> LoadedMcpKey {
        LoadedMcpKey {
            instance: None,
            server: server.to_owned(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_servers_reconnect_is_shared_and_spaced_out() {
        let retries = LoadedMcpRetries::default();
        let attempts = AtomicU32::new(0);
        let attempt = || async {
            attempts.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_secs(4)).await;
        };

        // Callers that come together share one attempt, and wait for it.
        let started = tokio::time::Instant::now();
        futures_util::future::join3(
            retries.attempt(key("docs"), attempt()),
            retries.attempt(key("docs"), attempt()),
            retries.attempt(key("docs"), attempt()),
        )
        .await;
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert_eq!(started.elapsed(), std::time::Duration::from_secs(4));

        // Another server is its own.
        retries.attempt(key("search"), attempt()).await;
        assert_eq!(attempts.load(Ordering::SeqCst), 2);

        // Within the interval nothing is tried, and nothing waits.
        let started = tokio::time::Instant::now();
        retries.attempt(key("docs"), attempt()).await;
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(started.elapsed(), std::time::Duration::ZERO);

        // After it, the server is tried again.
        tokio::time::advance(LOADED_MCP_RETRY_INTERVAL).await;
        retries.attempt(key("docs"), attempt()).await;
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
    }
}
