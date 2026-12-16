//! The contract between Cookie Agent's engine and the tools it runs.
//!
//! A tool provider implements [`ToolProvider`]: it declares [`ToolSpec`]s,
//! prepares calls into [`PreparedTool`]s, and executes them with a
//! [`ToolExecutionContext`]. Everything a provider needs lives here, so tool
//! crates depend on this crate and the protocol types, never on the engine.
//!
//! The engine provides the host services a call uses through traits defined
//! here: [`ProgressCapture`] (output capture), [`ToolArtifacts`] (artifact
//! retention and reads), and a [`DetachPoint`] through which a
//! background-capable tool says when the host may detach it. The runtime
//! identity types ([`ToolOrigin`],
//! [`RuntimeInfo`], [`WorkspaceContext`]) say which runtime a tool belongs to,
//! as specified in `docs/site/specs/runtimes.md`.
//!
//! [`protocol`] holds the wire types of the runtime protocol that connects
//! the daemon to a runtime in another task or process, and [`rpc`] the
//! JSON-RPC peer both ends run.

pub mod authoring;
pub mod context;
pub mod display;
mod error;
mod execution;
pub mod media;
mod prepared;
pub mod process_scope;
mod producers;
pub mod protocol;
mod provider;
pub mod reconnect;
pub mod rpc;
mod runtime;
pub mod shell_environment;
pub mod text_tools;

pub use error::ToolError;
pub use execution::{
    ArtifactHead, ArtifactReadPage, DetachPoint, DetachWatch, Detachable, ProgressCapture,
    ProgressSink, ToolArtifacts, ToolExecutionContext, ToolPreparationContext, ToolProgress,
    TurnAgentContext, UnknownBlockReporter,
};
pub use media::AdapterFamily;
pub use prepared::{
    PreparedDeclaration, PreparedExecutor, PreparedExecutorCell, PreparedSerializationKey,
    PreparedTool, ResourceScope, ToolCompletion, WorkspaceAgentMdTarget, bounded_tool_display,
    sanitize_tool_display, text_head,
};
pub use producers::{ProducerChannel, ProducerMessage};
pub use provider::{
    PromptSection, ProvidedToolSource, SessionToolContext, ToolCall, ToolCollision,
    ToolConcurrency, ToolGroup, ToolProvider, ToolResultTruncationPolicy, ToolSpec, run_title,
    tool_presentation, tool_title_only,
};
pub use runtime::{
    CodingToolsFactory, DiagnosticTail, LocalRuntime, MAX_ATTACHMENT_NAME_BYTES, RuntimeConnection,
    RuntimeConnector, RuntimeInfo, RuntimeKind, RuntimeOptions, ToolOrigin, WorkspaceContext,
    coding_attachment_name,
};
