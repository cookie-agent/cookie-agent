//! Tool layers and runtimes: where a tool comes from and which workspace it
//! sees.
//!
//! Not to be confused with `crate::runtime` (the engine internals: sessions,
//! runs, the model loop) or [`crate::PublishedRuntime`] (the compiled model
//! runtime published to clients). Here a *runtime* is a source of tools and
//! workspace context, as specified in `docs/site/specs/runtimes.md`.
//!
//! The engine composes a session's tool list from:
//!
//! 1. The **base layer** ([`ToolLayer::Base`]): tools the daemon implements
//!    for its own orchestration (delegation, messaging, skills, goals,
//!    `read_artifact`). It is not a runtime and has no workspace.
//! 2. The session's **attachments**, in attach order: capability instances
//!    that the [`RuntimeRegistry`] opens from [`RuntimeTemplate`]s, one per
//!    (runtime ID, capability, canonical workspace), shared by every session
//!    attached to them. The built-in templates are the **global runtime** (ID `global`):
//!    top-level MCP servers, plugins, and a `web_fetch` declared
//!    `ToolCollision::Fallback`, no workspace, called in-process; and the
//!    **local coding runtime** (ID `local`): `read`, `write`, `edit`, `bash`,
//!    and `web_fetch` in the daemon's working directory, reached over the
//!    runtime protocol (`remote`) in production.
//!
//! [`compose`] turns the sources' tools into published names, prefixing
//! collisions with the attachment name. Every tool is traced to its
//! [`ToolOrigin`]. Preparation, permission decisions, and visibility read the
//! workspace of that origin, never the daemon's working directory, which only
//! locates the session store.
//!
//! The runtime identity types ([`ToolOrigin`], `RuntimeInfo`,
//! `WorkspaceContext`) live in `cookie_agent_runtime_api`, which tool
//! providers depend on; this module composes them.

use std::sync::Arc;

use cookie_agent_runtime_api::{ToolOrigin, ToolProvider};

mod acp_hub;
mod builtin;
mod composition;
mod dial_in;
mod liveness;
mod mcp_hub;
mod per_session;
mod process;
mod registry;
mod remote;
mod temporary;

pub(crate) use acp_hub::{AcpHub, AcpRelayHandler};
#[cfg(test)]
pub(crate) use builtin::coding_capability;
pub(crate) use builtin::daemon_home;
pub(crate) use builtin::{GlobalTemplate, LocalTemplate};
pub(crate) use composition::{ComposedTool, Composition, compose, composition_source};
pub(crate) use cookie_agent_runtime_api::reconnect::{ReconnectOutcome, ReconnectPolicy};
pub use dial_in::DialInRefusal;
pub(crate) use dial_in::{DialInTemplate, not_connected};
pub(crate) use liveness::Liveness;
pub(crate) use mcp_hub::McpHub;
pub use mcp_hub::McpServerFailure;
pub(crate) use mcp_hub::NetRelayHandler;
pub(crate) use per_session::PerSessionTemplate;
pub(crate) use process::ProcessConnector;
pub use registry::{
    RuntimeAcpAgents, RuntimeActivity, RuntimeFailure, RuntimeInstanceStatus,
    RuntimeInstanceSummary, RuntimeListingState, RuntimeShellEnvironment, RuntimeTemplate,
    RuntimeTemplateSummary, StartError, StartedRuntime,
};
pub(crate) use registry::{RuntimeInstance, RuntimeRegistry};
pub(crate) use remote::{
    ClientExtension, FsFault, FsHttpFault, HostedMcpServer, InstanceConnection, PluginStart,
    ProtocolTemplate, RuntimeClient, RuntimeProducerCall, RuntimeProducerHost,
    register_configured_templates, runtime_settings,
};
pub(crate) use temporary::ProcessRecords;

/// Where [`crate::Engine::try_register_tool_provider`] adds a provider.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToolLayer {
    /// The daemon's base layer.
    Base,
    /// The global runtime instance.
    Global,
    /// The local coding runtime instance.
    Local,
}

/// A provider together with the layer or runtime attachment that owns it.
#[derive(Clone)]
pub(crate) struct SourcedProvider {
    /// The session's attachment name; `None` for the base layer.
    pub(crate) attachment: Option<cookie_agent_protocol::AttachmentName>,
    /// The instance generation; `0` for the base layer.
    pub(crate) generation: u64,
    pub(crate) origin: ToolOrigin,
    pub(crate) provider: Arc<dyn ToolProvider>,
}
