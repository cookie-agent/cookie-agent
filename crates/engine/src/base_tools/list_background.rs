//! `list_background`: the calling session's running background calls and
//! subagent turns, as in the client panel.

use async_trait::async_trait;
use cookie_agent_protocol::{
    ApprovalResourceSource, PermissionAction, PersistedToolResult as ToolResult,
    PreparedBindingLifetime,
};
use cookie_agent_runtime_api::{
    PreparedExecutor, PreparedTool, SessionToolContext, ToolCall, ToolCompletion, ToolConcurrency,
    ToolError, ToolExecutionContext, ToolPreparationContext, ToolProvider, ToolSpec,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{parse_args, prepared_operation, prepared_resource, safe_title, schema, tool_error};
use crate::Engine;

pub(crate) const TOOL_NAME: &str = "list_background";

pub(super) struct ListBackgroundTool {
    engine: Engine,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
struct ListBackgroundArgs {}

fn parse_list_args(value: serde_json::Value) -> Result<ListBackgroundArgs, ToolError> {
    if !value.is_object() {
        return Err(ToolError::execution(
            "list_background takes no arguments: pass `{}`",
        ));
    }
    parse_args(TOOL_NAME, value)
}

impl ListBackgroundTool {
    pub(super) fn new(engine: Engine) -> Self {
        Self { engine }
    }

    pub(super) fn spec() -> ToolSpec {
        ToolSpec {
            background: false,
            background_default: false,
            collision: Default::default(),
            output: Default::default(),
            concurrency: ToolConcurrency::Parallel,
            result_truncation: Default::default(),
            name: TOOL_NAME.into(),
            permission_name: None,
            description: "List the calls of this session running in the background, and the turns its subagents are running: each one's job ID or subagent session ID, tool, what it runs, and how long it has run. Read a call's output with `read_artifact` by its job ID, and a subagent's status and latest result with `read_subagent_result` by its session ID; stop a call with `stop_background(job=…)` and a subagent's turn with `stop_background(subagent=…)`.".into(),
            parameters: schema::<ListBackgroundArgs>(),
        }
    }
}

#[async_trait]
impl ToolProvider for ListBackgroundTool {
    fn provider_id(&self) -> &'static str {
        "builtin.list_background"
    }

    fn tool_group(&self, _tool: &str) -> Option<cookie_agent_runtime_api::ToolGroup> {
        Some(super::StopBackgroundTool::GROUP)
    }

    fn tools_for_session(&self, _: &SessionToolContext) -> Result<Vec<ToolSpec>, ToolError> {
        Ok(vec![Self::spec()])
    }

    fn get_permission_name(name: &str) -> Result<Option<&'static str>, ToolError> {
        if name != TOOL_NAME {
            return Err(ToolError::execution(
                "list_background provider received another tool",
            ));
        }
        Ok(None)
    }

    fn get_permission_resource(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Result<(Option<&'static str>, Option<String>), ToolError> {
        Self::get_permission_name(name)?;
        parse_list_args(arguments.clone())?;
        Ok((None, None))
    }

    fn get_display_argument(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Result<String, ToolError> {
        Self::get_permission_name(name)?;
        parse_list_args(arguments.clone())?;
        Ok(String::new())
    }

    async fn prepare(
        &self,
        ctx: ToolPreparationContext,
        call: ToolCall,
    ) -> Result<PreparedTool, ToolError> {
        Self::get_permission_name(&call.name)?;
        let args = parse_list_args(call.arguments)?;
        // Only a prepared-operation identity, not an evaluated permission.
        let action = PermissionAction::new("background").map_err(tool_error)?;
        let resource = prepared_resource(
            action.clone(),
            "background",
            b"background",
            b"background",
            PreparedBindingLifetime::ProcessLocal,
            ApprovalResourceSource::PrimaryOperation,
        )?;
        let operation = prepared_operation(
            TOOL_NAME,
            &args,
            vec![(action, "list")],
            vec![resource],
            ctx.session.to_string().as_bytes(),
        )?;
        PreparedTool::new(
            operation,
            serde_json::to_value(&args).map_err(tool_error)?,
            None,
            Box::new(ListBackgroundExecutor {
                engine: self.engine.clone(),
                session: ctx.session,
            }),
        )
    }
}

struct ListBackgroundExecutor {
    engine: Engine,
    session: cookie_agent_protocol::SessionId,
}

#[async_trait]
impl PreparedExecutor for ListBackgroundExecutor {
    async fn execute(
        self: Box<Self>,
        context: ToolExecutionContext,
    ) -> Result<ToolCompletion, ToolError> {
        if self.session != context.session {
            return Err(ToolError::operation_changed("session changed"));
        }
        let output = self.engine.list_background_text(context.session);
        Ok(ToolCompletion::single(ToolResult {
            title: safe_title("Background calls"),
            display: cookie_agent_runtime_api::bounded_tool_display(&output),
            output,
            background: None,
            retained_output: None,
            metadata: serde_json::Value::Null,
            attachments: Vec::new(),
            additional_messages: Vec::new(),
            loaded_tools: Vec::new(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_an_empty_object() {
        assert!(parse_list_args(serde_json::json!({})).is_ok());
        assert!(parse_list_args(serde_json::json!([])).is_err());
        assert!(parse_list_args(serde_json::json!({"job":"job_1a2b3c4d"})).is_err());
    }
}
