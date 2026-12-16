//! `stop_background`: stops a background call, as
//! `docs/site/specs/background-tools.md` section 6 specifies.
//!
//! A base-layer tool that declares no permission: it can only reach the
//! session tree's own background calls. The engine publishes it only while
//! the model can see a background-capable tool.

use async_trait::async_trait;
use cookie_agent_protocol::{
    ApprovalResourceSource, PermissionAction, PersistedToolResult as ToolResult,
    PreparedBindingLifetime,
};
use cookie_agent_runtime_api::{
    PreparedExecutor, PreparedTool, SessionToolContext, ToolCall, ToolError, ToolExecutionContext,
    ToolPreparationContext, ToolProvider, ToolSpec,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    base_presentation, parse_args, prepared_operation, prepared_resource, safe_title, schema,
    tool_error,
};
use crate::Engine;

pub(crate) const TOOL_NAME: &str = "stop_background";

pub struct StopBackgroundTool {
    engine: Engine,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
struct StopBackgroundArgs {
    /// The background call to stop, by the job ID from the result that moved it to the background, such as `job_1a2b3c4d`. Give this or `subagent`, not both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    job: Option<String>,
    /// The subagent whose turn to stop, by its session ID, such as `explore_1a2b3c4d`. Give this or `job`, not both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subagent: Option<String>,
}

/// What one `stop_background` call stops.
#[derive(Clone, Debug)]
enum Target {
    Job(String),
    Subagent(String),
}

impl Target {
    fn from_args(args: &StopBackgroundArgs) -> Result<Self, ToolError> {
        match (&args.job, &args.subagent) {
            (Some(job), None) => Ok(Self::Job(job.clone())),
            (None, Some(subagent)) => Ok(Self::Subagent(subagent.clone())),
            (Some(_), Some(_)) => Err(ToolError::execution(
                "give either `job` (a background call's job ID) or `subagent` (a subagent's session ID), not both",
            )),
            (None, None) => Err(ToolError::execution(
                "name what to stop: `job` with a background call's job ID, such as `job_1a2b3c4d`, or `subagent` with a subagent's session ID, such as `explore_1a2b3c4d`",
            )),
        }
    }

    fn reference(&self) -> &str {
        match self {
            Self::Job(reference) | Self::Subagent(reference) => reference,
        }
    }

    fn parameter(&self) -> &'static str {
        match self {
            Self::Job(_) => "job",
            Self::Subagent(_) => "subagent",
        }
    }
}

fn parse_target(arguments: &serde_json::Value) -> Result<(StopBackgroundArgs, Target), ToolError> {
    let args: StopBackgroundArgs = parse_args(TOOL_NAME, arguments.clone())?;
    let target = Target::from_args(&args)?;
    Ok((args, target))
}

impl StopBackgroundTool {
    pub(crate) fn new(engine: Engine) -> Self {
        Self { engine }
    }

    #[must_use]
    pub fn spec() -> ToolSpec {
        ToolSpec {
            background: false,
            background_default: false,
            collision: Default::default(),
            output: Default::default(),
            concurrency: cookie_agent_runtime_api::ToolConcurrency::Parallel,
            result_truncation: Default::default(),
            name: TOOL_NAME.into(),
            permission_name: None,
            description: "Stop a call running in the background, by its `job`, or the turn a subagent is running, by its `subagent` session ID. A call's <background_result> still arrives, with status \"stopped\" and the output it produced; it returns once the call has ended. A subagent's <subagent_report> follows with status \"stopped\", and the subagent can still take work through `send_message`.".into(),
            parameters: schema::<StopBackgroundArgs>(),
        }
    }
}

impl StopBackgroundTool {
    /// The group this provider's tools are announced under when deferred.
    pub const GROUP: cookie_agent_runtime_api::ToolGroup = cookie_agent_runtime_api::ToolGroup::new(
        "background",
        "List and stop calls running in the background.",
    );
}
#[async_trait]
impl ToolProvider for StopBackgroundTool {
    fn provider_id(&self) -> &'static str {
        "builtin.stop_background"
    }

    fn tool_group(&self, _tool: &str) -> Option<cookie_agent_runtime_api::ToolGroup> {
        Some(Self::GROUP)
    }

    fn tools_for_session(&self, _: &SessionToolContext) -> Result<Vec<ToolSpec>, ToolError> {
        Ok(vec![Self::spec()])
    }

    fn get_permission_name(tool_name: &str) -> Result<Option<&'static str>, ToolError> {
        match tool_name {
            TOOL_NAME => Ok(None),
            _ => Err(ToolError::execution(
                "stop_background provider received another tool",
            )),
        }
    }

    fn get_permission_resource(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Result<(Option<&'static str>, Option<String>), ToolError> {
        let permission_name = Self::get_permission_name(name)?;
        let (_, target) = parse_target(arguments)?;
        Ok((permission_name, Some(target.reference().to_owned())))
    }

    fn get_display_argument(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Result<String, ToolError> {
        Self::get_permission_name(name)?;
        let (_, target) = parse_target(arguments)?;
        Ok(target.reference().to_owned())
    }

    fn presentation(&self, call: &ToolCall) -> cookie_agent_protocol::PreparedPresentation {
        match parse_target(&call.arguments) {
            Ok((_, target)) if call.name == TOOL_NAME => base_presentation(
                &format!("Stop {}", target.reference()),
                cookie_agent_protocol::ToolHint::GENERIC,
                target.reference(),
                vec![(target.parameter(), target.reference().to_owned())],
            ),
            _ => cookie_agent_runtime_api::tool_title_only(&call.name),
        }
    }

    async fn prepare(
        &self,
        ctx: ToolPreparationContext,
        call: ToolCall,
    ) -> Result<PreparedTool, ToolError> {
        Self::get_permission_name(&call.name)?;
        let (args, target) = parse_target(&call.arguments)?;
        // No rule is evaluated; the capability only names the operation.
        let action = PermissionAction::new(TOOL_NAME).map_err(tool_error)?;
        let binding = serde_json::to_vec(&args).map_err(tool_error)?;
        let resource = prepared_resource(
            action.clone(),
            match target {
                Target::Job(_) => "background-job",
                Target::Subagent(_) => "subagent",
            },
            target.reference().as_bytes(),
            &binding,
            PreparedBindingLifetime::ProcessLocal,
            ApprovalResourceSource::PrimaryOperation,
        )?;
        let operation = prepared_operation(
            TOOL_NAME,
            &args,
            vec![(action, "stop")],
            vec![resource],
            ctx.session.to_string().as_bytes(),
        )?;
        let normalized = serde_json::to_value(&args).map_err(tool_error)?;
        PreparedTool::new(
            operation,
            normalized,
            None,
            Box::new(StopBackgroundExecutor {
                engine: self.engine.clone(),
                target: target.clone(),
            }),
        )?
        .with_policy_labels(vec![target.reference().to_owned()])
    }
}

struct StopBackgroundExecutor {
    engine: Engine,
    target: Target,
}

#[async_trait]
impl PreparedExecutor for StopBackgroundExecutor {
    async fn execute(
        self: Box<Self>,
        context: ToolExecutionContext,
    ) -> Result<cookie_agent_runtime_api::ToolCompletion, ToolError> {
        let actor = crate::runtime::BackgroundActor::Model;
        let (title, follows) = match &self.target {
            Target::Job(job) => {
                self.engine
                    .stop_background_call(context.session, job, actor)
                    .await
                    .map_err(tool_error)?;
                (
                    "Background call stopped",
                    "Its <background_result> follows with status \"stopped\".",
                )
            }
            Target::Subagent(subagent) => {
                self.engine
                    .stop_subagent_turn(context.session, subagent, actor)
                    .await
                    .map_err(tool_error)?;
                (
                    "Subagent turn stopped",
                    "Its <subagent_report> follows with status \"stopped\".",
                )
            }
        };
        let reference = self.target.reference();
        Ok(cookie_agent_runtime_api::ToolCompletion::single(
            ToolResult {
                title: safe_title(title),
                output: format!("Stopped {reference}. {follows}"),
                display: Vec::new(),
                background: None,
                retained_output: None,
                metadata: serde_json::json!({self.target.parameter(): reference}),
                attachments: Vec::new(),
                additional_messages: Vec::new(),
                loaded_tools: Vec::new(),
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_names_exactly_one_of_job_and_subagent() {
        let target = |arguments: serde_json::Value| parse_target(&arguments).map(|(_, t)| t);
        assert!(matches!(
            target(serde_json::json!({"job": "job_1a2b3c4d"})),
            Ok(Target::Job(job)) if job == "job_1a2b3c4d"
        ));
        assert!(matches!(
            target(serde_json::json!({"subagent": "explore_1a2b3c4d"})),
            Ok(Target::Subagent(subagent)) if subagent == "explore_1a2b3c4d"
        ));
        // Both, or neither, is refused, and the refusal names both parameters.
        for arguments in [
            serde_json::json!({"job": "job_1a2b3c4d", "subagent": "explore_1a2b3c4d"}),
            serde_json::json!({}),
        ] {
            let error = target(arguments)
                .expect_err("one of job and subagent")
                .message();
            assert!(
                error.contains("`job`") && error.contains("`subagent`"),
                "{error}"
            );
        }
    }

    #[test]
    fn the_schema_requires_neither_parameter_alone() {
        let parameters = StopBackgroundTool::spec().parameters;
        assert!(parameters["properties"]["job"].is_object());
        assert!(parameters["properties"]["subagent"].is_object());
        assert!(
            parameters["required"]
                .as_array()
                .is_none_or(|required| required.is_empty()),
            "{parameters}"
        );
    }
}
