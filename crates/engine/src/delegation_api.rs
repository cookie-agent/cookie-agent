use std::{future::Future, pin::Pin};

use cookie_agent_protocol::{
    AgentId, InvocationId, PersistedToolResult as ToolResult, RunId, SessionId, ToolCallId,
};
use serde::{Deserialize, Serialize};

use crate::runtime::{Engine, EngineError};

pub(crate) fn delegate_result_matches_child(
    result: &ToolResult,
    child_session_id: SessionId,
) -> bool {
    let expected = serde_json::json!(child_session_id);
    result
        .metadata
        .get("session_id")
        .or_else(|| result.metadata.get("child_session_id"))
        == Some(&expected)
}

/// Immutable arguments for one delegate-tool invocation.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DelegateInvocation {
    pub parent_session_id: SessionId,
    pub parent_run_id: RunId,
    pub parent_tool_call_id: ToolCallId,
    pub agent: AgentId,
    pub description: String,
    pub prompt: String,
    pub background: bool,
    /// Handle or full UUID of an existing subagent to resume. Resolved against
    /// the parent's tree at admission.
    pub resume_session_id: Option<String>,
    pub inherit_context: bool,
    /// The runtime capabilities a root gives the child in place of its own
    /// attachments (`docs/site/specs/runtime-delegation.md` section 2);
    /// `None` inherits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Vec<DelegatedCapability>>,
    /// What the call's `model` wrote (`docs/site/specs/delegate-model-effort.md`
    /// section 3); `None` runs the agent's own models.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// What the call's `effort` wrote; `None` or a negative number runs
    /// each model's default level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<i64>,
}

/// One runtime capability a delegated child works through.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DelegatedCapability {
    pub runtime_id: cookie_agent_protocol::RuntimeId,
    pub capability: cookie_agent_protocol::CapabilityName,
    /// The directory on that runtime's machine, as the model wrote it;
    /// required exactly when the capability takes one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

/// Stable child identity returned to the delegate tool provider.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DelegateHandle {
    pub invocation_id: InvocationId,
    pub child_session_id: SessionId,
    pub child_run_id: Option<RunId>,
}

/// A delegate wait. A consumer that abandons it releases the delegation to
/// the background instead of cancelling the child.
pub struct DelegateAwait {
    pub(crate) future: Pin<Box<dyn Future<Output = Result<ToolResult, EngineError>> + Send>>,
    pub(crate) engine: Engine,
    pub(crate) handle: DelegateHandle,
    pub(crate) completed: bool,
}

impl Future for DelegateAwait {
    type Output = Result<ToolResult, EngineError>;

    fn poll(
        mut self: Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let result = self.future.as_mut().poll(context);
        if result.is_ready() {
            self.completed = true;
        }
        result
    }
}

impl Drop for DelegateAwait {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        // The caller stopped waiting: the call moved to the background or
        // its run was cancelled. The child keeps running and reports itself.
        self.engine.release_foreground_delegate(self.handle);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delegate_result_requires_the_recorded_child_identity() {
        let child = SessionId::new_v7();
        let other = SessionId::new_v7();
        for key in ["session_id", "child_session_id"] {
            for (value, expected) in [
                (serde_json::json!(child), true),
                (serde_json::json!(other), false),
                (serde_json::Value::Null, false),
            ] {
                let result = ToolResult {
                    display: Vec::new(),
                    background: None,
                    retained_output: None,
                    title: cookie_agent_protocol::SafeDisplayText::new("Delegate cancelled")
                        .unwrap(),
                    output: String::new(),
                    metadata: serde_json::json!({key: value}),
                    attachments: Vec::new(),
                    additional_messages: Vec::new(),
                    loaded_tools: Vec::new(),
                };
                assert_eq!(delegate_result_matches_child(&result, child), expected);
            }
        }
    }
}
