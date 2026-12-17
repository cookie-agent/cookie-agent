use crate::{DelegateInvocation, Engine};
use async_trait::async_trait;
use cookie_agent_protocol::{
    AgentId, ApprovalResourceSource, PermissionAction, PersistedToolResult as ToolResult,
    PreparedBindingLifetime,
};
use cookie_agent_runtime_api::{
    PreparedExecutor, PreparedTool, PromptSection, SessionToolContext, ToolCall, ToolError,
    ToolExecutionContext, ToolPreparationContext, ToolProvider, ToolSpec,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{base_presentation, prepared_operation, prepared_resource};
use crate::runtime::delegation::listing::SubagentGroup;
use crate::runtime::delegation::runtimes::{CapabilitiesParam, CapabilityArg};

const DEFAULT_RESULT_LIMIT: i64 = 2_000;

pub(crate) fn result_truncation_policy(
    tool_name: &str,
) -> cookie_agent_runtime_api::ToolResultTruncationPolicy {
    if matches!(
        tool_name,
        "read_subagent_result" | "delegate_subagent" | "list_subagents"
    ) {
        cookie_agent_runtime_api::ToolResultTruncationPolicy::OptOut
    } else {
        cookie_agent_runtime_api::ToolResultTruncationPolicy::Bounded
    }
}

pub struct DelegateToolProvider {
    engine: Engine,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
struct DelegateArgs {
    /// Short (3-5 words) summary of the task.
    description: String,
    /// Full task brief with objective, context, and deliverable.
    prompt: String,
    /// The agent to start, from `list_agents` with `for` set to `"subagent"`.
    agent: AgentId,
    /// Start a new subagent with this conversation's user and assistant text
    /// (no tool calls or results, at most 64 KiB, oldest dropped first).
    #[serde(default)]
    inherit_context: bool,
    /// The runtime capabilities the subagent works through; a root only.
    /// [`DelegateToolProvider::specs`] describes it per session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    capabilities: Option<Vec<CapabilityArg>>,
    /// The model the new subagent runs on, in place of its agent's own: for a native agent a model key such as `openai/gpt-6.2-sol`, or `default_model`, `small_model`, or `utility_model`; for an ACP agent one of its own model values. `list_agents` lists them. Leave it out to run the agent's own models.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    /// How much the new subagent thinks: 0 is its model's least thinking, 100 its most, laid over that model's own levels. A negative number runs each model's default level.
    #[serde(default = "no_effort", skip_serializing_if = "is_no_effort")]
    #[schemars(extend("default" = -1))]
    effort: i64,
}

/// An `effort` that names no level: each model's default level.
pub(crate) const fn no_effort() -> i64 {
    -1
}

pub(crate) const fn is_no_effort(effort: &i64) -> bool {
    *effort == -1
}

/// What each `capabilities` item does and how to write it.
const CAPABILITY_ITEMS: &str = "Each item gives the subagent one runtime capability to work through, at `workspace` when the capability takes one. These are runtime capabilities, where the subagent works, not its tools or permissions. Write each as the full `<runtime_id>/<capability_id>`, from a `<runtime id=…>` and one of its `<capability id=…>` in `list_runtimes`, e.g. `labpc/coding`. The subagent also has `global` whenever this session does.";

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
struct GetResultArgs {
    /// A subagent of your session tree, by its session ID, such as
    /// `explore_1a2b3c4d`, or full UUID.
    subagent: String,
    /// The 1-based line of the result to start at; a negative one counts back from the end, so -50 starts at the 50th line from the end. Defaults to 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 1))]
    offset: Option<i64>,
    /// The most lines to return; 0 or less returns as many as fit in one page. Defaults to 2000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = DEFAULT_RESULT_LIMIT))]
    limit: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
struct ListSubagentsArgs {
    /// The groups to list: `running` (running, waiting for approval or input, queued, or with background work), `idle`, and `archived`. Archived subagents are always counted in the result's header, and listed only when asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = ["running", "idle"]))]
    status: Option<Vec<SubagentGroup>>,
    /// The 1-based row of each group to start at; a negative one counts back from the end, so -10 starts at the 10th row from the end. Defaults to 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 1))]
    offset: Option<i64>,
    /// The most rows of each group to return; 0 or less returns as many as fit in one page. Defaults to 2000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = DEFAULT_RESULT_LIMIT))]
    limit: Option<i64>,
}

enum DelegateExecutor {
    Invoke {
        engine: Engine,
        call_id: cookie_agent_protocol::ToolCallId,
        args: DelegateArgs,
        capabilities: Option<Vec<crate::DelegatedCapability>>,
    },
    GetResult {
        engine: Engine,
        args: GetResultArgs,
    },
    List {
        engine: Engine,
        groups: Vec<SubagentGroup>,
        request: cookie_agent_runtime_api::text_tools::LineRequest,
    },
}

impl DelegateToolProvider {
    #[must_use]
    pub fn new(engine: Engine) -> Self {
        Self { engine }
    }

    /// Delegation tool specs; `agent` enumerates `targets`, and
    /// `delegate_subagent` has `capabilities` as `capabilities` says.
    pub(crate) fn specs(targets: &[&str], capabilities: CapabilitiesParam) -> Vec<ToolSpec> {
        let mut parameters = cookie_agent_runtime_api::authoring::schema::<DelegateArgs>();
        let properties = &mut parameters["properties"];
        properties["agent"]["enum"] = serde_json::json!(targets);
        let mut required = Vec::new();
        let when = match capabilities {
            CapabilitiesParam::Absent => None,
            CapabilitiesParam::Optional => {
                Some("Optional. Leave it out and the subagent inherits this session's attachments.")
            }
            CapabilitiesParam::Required => {
                required.push("capabilities");
                Some(
                    "Required: this session has only `global` attached and no workspace, so name where the work happens. Call `list_runtimes` to see the machines and runtimes.",
                )
            }
        };
        match when {
            Some(when) => {
                let capabilities = &mut properties["capabilities"];
                capabilities["minItems"] = serde_json::json!(1);
                capabilities["description"] =
                    serde_json::json!(format!("{when} {CAPABILITY_ITEMS}"));
            }
            None => {
                if let Some(properties) = properties.as_object_mut() {
                    properties.remove("capabilities");
                }
                if let Some(parameters) = parameters.as_object_mut() {
                    parameters.remove("$defs");
                }
            }
        }
        if let Some(listed) = parameters["required"].as_array_mut() {
            listed.extend(required.into_iter().map(serde_json::Value::from));
        }
        vec![
        ToolSpec {
            background: true,
            background_default: false,
            collision: Default::default(),
            output: Default::default(),
            concurrency: cookie_agent_runtime_api::ToolConcurrency::Parallel,
            result_truncation: result_truncation_policy("delegate_subagent"),
            name: "delegate_subagent".into(),
            permission_name: Some("subagent".into()),
            description: "Delegate a self-contained task to a specialist agent. Pass `model` or `effort` to run it on another model or at another level of thinking than the agent's default; choose a costlier model or a higher effort only when the task needs it. In the foreground (default) the call waits for the subagent's first turn and returns its result. In the background it returns at once with the subagent's session ID. Every later turn of the subagent, and the first one when it runs in the background, arrives as a <subagent_report> that wakes this session, so to wait for one, tell the user and end your turn. To give a subagent follow-up work, send it a message with `send_message` rather than delegating again: it keeps what it learned.".into(),
            parameters,
        },
        ToolSpec {
            background: false,
            background_default: false,
            collision: Default::default(),
            output: Default::default(),
            concurrency: Default::default(),
            result_truncation: result_truncation_policy("read_subagent_result"),
            name: "read_subagent_result".into(),
            permission_name: None,
            description: "Read the current status and latest result of a subagent in your session tree, such as the full output a <subagent_report> cut short, or the work of a subagent another agent of the tree delegated. This call returns immediately; it never waits. Name the subagent by its session ID, such as `explore_1a2b3c4d`; any session of the tree but your own is visible. The result comes back as numbered lines, `N: text`, counting from 1, as `read` returns a file: `offset` is the 1-based line to start at (default 1), or, when negative, how many lines before the end to start (-50 reads the last 50 lines), and `limit` the most lines to return (default 2000); a line longer than 4 KiB is cut, and a page that leaves lines out ends with a note such as `[120 more lines; continue with offset=2001]`. A <subagent_report> cut short names the offset to continue from.".into(),
            parameters: cookie_agent_runtime_api::authoring::schema::<GetResultArgs>(),
        },
        ToolSpec {
            background: false,
            background_default: false,
            collision: Default::default(),
            output: Default::default(),
            concurrency: cookie_agent_runtime_api::ToolConcurrency::Parallel,
            result_truncation: result_truncation_policy("list_subagents"),
            name: "list_subagents".into(),
            permission_name: None,
            description: "List the subagents this session delegated (its direct children), in three groups, each newest activity first: `running` (running, waiting for approval or input, queued, or with background work), `idle`, and `archived` (packed away after a long idle; still readable and messageable). Each row gives the subagent's session ID, such as `explore_1a2b3c4d`, its agent, the model and level it last ran on, title, state, when it was last active (or archived), and how many subagents of its own it has. By default it lists running and idle ones and only counts the archived ones; pass `status` to choose the groups. `offset` and `limit` page each group on its own: rows are numbered `N: ...` from 1, a negative `offset` counts back from the end, and a group cut short ends with a note such as `[20 more rows; continue with offset=2001]`. Give a subagent more work with `send_message` (an archived one is unarchived first), and read its latest result with `read_subagent_result`.".into(),
            parameters: cookie_agent_runtime_api::authoring::schema::<ListSubagentsArgs>(),
        },
    ]
    }

    fn targets(
        &self,
        session: cookie_agent_protocol::SessionId,
    ) -> Result<Vec<AgentId>, ToolError> {
        self.engine
            .delegate_targets(session)
            .map_err(|error| ToolError::execution(error.to_string()))
    }

    fn capabilities_param(
        &self,
        session: cookie_agent_protocol::SessionId,
    ) -> Result<CapabilitiesParam, ToolError> {
        self.engine
            .delegate_capabilities_param(session)
            .map_err(|error| ToolError::execution(error.to_string()))
    }

    fn operation(
        ctx: &ToolPreparationContext,
        name: &str,
        args: &impl Serialize,
        operation_name: &str,
        agent: &AgentId,
    ) -> Result<PreparedToolParts, ToolError> {
        let resource = prepared_resource(
            PermissionAction::SUBAGENT,
            "agent",
            agent.as_str().as_bytes(),
            agent.as_str().as_bytes(),
            PreparedBindingLifetime::RestartStable,
            ApprovalResourceSource::PrimaryOperation,
        )?;
        let cwd = ctx.context_bytes();
        Ok(PreparedToolParts {
            operation: prepared_operation(
                name,
                args,
                vec![(PermissionAction::SUBAGENT, operation_name)],
                vec![resource],
                &cwd,
            )?,
            policy_label: agent.to_string(),
        })
    }
}

impl DelegateToolProvider {
    /// Checks `args.capabilities` against this session's schema (section
    /// 2.1 of the runtime delegation spec) and the daemon's runtimes now.
    fn check_capabilities(
        &self,
        session: cookie_agent_protocol::SessionId,
        args: &DelegateArgs,
    ) -> Result<Option<Vec<crate::DelegatedCapability>>, ToolError> {
        let param = self.capabilities_param(session)?;
        let Some(items) = &args.capabilities else {
            return if param == CapabilitiesParam::Required {
                Err(ToolError::execution(
                    "capabilities is required: this session has only `global` attached and no workspace, so name where the subagent works; call `list_runtimes` to see the runtimes",
                ))
            } else {
                Ok(None)
            };
        };
        if param == CapabilitiesParam::Absent {
            return Err(ToolError::execution(
                "unknown field `capabilities`, expected one of `description`, `prompt`, `agent`, `inherit_context`, `model`, `effort`",
            ));
        }
        let capabilities = items
            .iter()
            .map(CapabilityArg::parse)
            .collect::<Result<Vec<_>, _>>()
            .map_err(ToolError::execution)?;
        self.engine
            .check_delegated_capabilities(&capabilities)
            .map_err(ToolError::execution)?;
        Ok(Some(capabilities))
    }
}

/// How an approval shows the capabilities a call gives its child.
fn capabilities_display(capabilities: &[CapabilityArg]) -> String {
    capabilities
        .iter()
        .map(|item| match &item.workspace {
            Some(workspace) => format!("{} at {workspace}", item.capability),
            None => item.capability.clone(),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

struct PreparedToolParts {
    operation: cookie_agent_protocol::PreparedOperationIdentity,
    policy_label: String,
}

impl DelegateToolProvider {
    /// The group this provider's tools are announced under when deferred.
    pub const GROUP: cookie_agent_runtime_api::ToolGroup = cookie_agent_runtime_api::ToolGroup::new(
        "delegation",
        "Subagents: hand a focused task to another agent, and collect its result.",
    );
}
#[async_trait]
impl ToolProvider for DelegateToolProvider {
    fn provider_id(&self) -> &'static str {
        "builtin.delegate"
    }

    fn tool_group(&self, _tool: &str) -> Option<cookie_agent_runtime_api::ToolGroup> {
        Some(Self::GROUP)
    }

    fn prompt_sections(&self, ctx: &SessionToolContext) -> Result<Vec<PromptSection>, ToolError> {
        let Some(targets) = ctx.prompt_delegate_targets() else {
            return Ok(Vec::new());
        };
        let targets = targets.collect::<Vec<_>>();
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        let mut body = String::from("Available subagents:");
        for (id, description) in targets {
            body.push_str("\n- ");
            body.push_str(id.as_str());
            body.push_str(": ");
            body.push_str(description);
        }
        // A session with only `global` hears how to reach a machine from the
        // runtimes block (`docs/site/specs/machines-on-demand.md` section
        // 2.4), whether or not it may delegate.
        Ok(vec![PromptSection {
            title: "Available subagents".into(),
            body,
        }])
    }

    fn tools_for_session(&self, ctx: &SessionToolContext) -> Result<Vec<ToolSpec>, ToolError> {
        let targets = self.targets(ctx.session)?;
        if !targets.is_empty() {
            return Ok(Self::specs(
                &targets.iter().map(AgentId::as_str).collect::<Vec<_>>(),
                self.capabilities_param(ctx.session)?,
            ));
        }
        // A subagent that may delegate to nobody still reads the results
        // of the other subagents of its tree.
        Ok(if self.engine.is_delegated(ctx.session) {
            Self::specs(&[], CapabilitiesParam::Absent)
                .into_iter()
                .filter(|spec| spec.name == "read_subagent_result")
                .collect()
        } else {
            Vec::new()
        })
    }

    fn get_permission_name(tool_name: &str) -> Result<Option<&'static str>, ToolError> {
        match tool_name {
            "delegate_subagent" => Ok(Some("subagent")),
            // Reading a result in the session's own tree asks no permission.
            "read_subagent_result" => Ok(None),
            // A listing tool declares no permission (AGENTS.md rule 17).
            "list_subagents" => Ok(None),
            _ => Err(ToolError::execution(
                "delegate provider received another tool",
            )),
        }
    }

    fn get_permission_resource(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Result<(Option<&'static str>, Option<String>), ToolError> {
        let permission_name = Self::get_permission_name(name)?;
        let resource = delegate_permission_resource(name, arguments)?;
        Ok((permission_name, resource))
    }

    fn get_display_argument(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Result<String, ToolError> {
        match name {
            "delegate_subagent" => Ok(parse_delegate(arguments)?.description),
            "read_subagent_result" => Ok(parse_result(arguments)?.subagent.to_string()),
            "list_subagents" => Ok(parse_list(arguments)?
                .status
                .map(|groups| {
                    groups
                        .iter()
                        .map(|group| group.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default()),
            _ => Err(ToolError::execution(
                "delegate provider received another tool",
            )),
        }
    }

    fn presentation(&self, call: &ToolCall) -> cookie_agent_protocol::PreparedPresentation {
        let hint = cookie_agent_protocol::ToolHint::DELEGATE;
        match call.name.as_str() {
            "delegate_subagent" => match parse_delegate(&call.arguments) {
                Ok(args) => {
                    let mut entries = vec![
                        ("agent", args.agent.to_string()),
                        ("description", args.description.clone()),
                    ];
                    if args.inherit_context {
                        entries.push(("inherit context", "yes".into()));
                    }
                    if let Some(model) = &args.model {
                        entries.push(("model", model.clone()));
                    }
                    if args.effort != -1 {
                        entries.push(("effort", args.effort.to_string()));
                    }
                    if let Some(capabilities) = &args.capabilities {
                        entries.push(("runtimes", capabilities_display(capabilities)));
                    }
                    entries.push(("prompt", args.prompt));
                    base_presentation(
                        &format!("Delegate to {}", args.agent),
                        hint,
                        &args.description,
                        entries,
                    )
                }
                Err(_) => cookie_agent_runtime_api::tool_title_only(&call.name),
            },
            "read_subagent_result" => match parse_result(&call.arguments) {
                Ok(args) => {
                    let mut entries = vec![("session", args.subagent.clone())];
                    if let Some(offset) = args.offset.filter(|offset| *offset != 1) {
                        entries.push(("offset", offset.to_string()));
                    }
                    entries.extend(args.limit.map(|limit| ("limit", limit.to_string())));
                    base_presentation(
                        &format!("Read subagent {}", args.subagent),
                        hint,
                        &args.subagent,
                        entries,
                    )
                }
                Err(_) => cookie_agent_runtime_api::tool_title_only(&call.name),
            },
            "list_subagents" => match parse_list(&call.arguments) {
                Ok(args) => {
                    let groups = args.status.as_deref().unwrap_or(&SubagentGroup::DEFAULT);
                    let groups = groups
                        .iter()
                        .map(|group| group.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    let mut entries = vec![("status", groups.clone())];
                    if let Some(offset) = args.offset.filter(|offset| *offset != 1) {
                        entries.push(("offset", offset.to_string()));
                    }
                    entries.extend(args.limit.map(|limit| ("limit", limit.to_string())));
                    base_presentation("List subagents", hint, &groups, entries)
                }
                Err(_) => cookie_agent_runtime_api::tool_title_only(&call.name),
            },
            _ => cookie_agent_runtime_api::tool_title_only(&call.name),
        }
    }

    async fn prepare(
        &self,
        ctx: ToolPreparationContext,
        call: ToolCall,
    ) -> Result<PreparedTool, ToolError> {
        let (parts, normalized, executor) = match call.name.as_str() {
            "delegate_subagent" => {
                let args = parse_delegate(&call.arguments)?;
                if args.description.trim().is_empty() || args.prompt.trim().is_empty() {
                    return Err(ToolError::execution(
                        "description and prompt must not be empty",
                    ));
                }
                if !self.targets(ctx.session)?.contains(&args.agent) {
                    return Err(ToolError::execution(
                        self.engine.delegate_refusal(ctx.session, &args.agent),
                    ));
                }
                let capabilities = self.check_capabilities(ctx.session, &args)?;
                let parts =
                    Self::operation(&ctx, "delegate_subagent", &args, "spawn", &args.agent)?;
                let normalized = serde_json::to_value(&args)
                    .map_err(|error| ToolError::execution(error.to_string()))?;
                let mut runtimes = capabilities
                    .iter()
                    .flatten()
                    .map(|capability| capability.runtime_id.to_string())
                    .collect::<Vec<_>>();
                runtimes.dedup();
                let executor = DelegateExecutor::Invoke {
                    engine: self.engine.clone(),
                    call_id: call.id,
                    args,
                    capabilities,
                };
                let prepared =
                    PreparedTool::new(parts.operation, normalized, None, Box::new(executor))?
                        .with_policy_labels(vec![parts.policy_label])?;
                // Each runtime the child gets is checked as
                // `subagent@<runtime>`; an inheriting call as plain
                // `subagent`.
                return Ok(prepared.with_permission_runtimes(runtimes));
            }
            "read_subagent_result" => {
                let mut args = parse_result(&call.arguments)?;
                let request = cookie_agent_runtime_api::text_tools::LineRequest::new(
                    args.offset,
                    Some(args.limit.unwrap_or(DEFAULT_RESULT_LIMIT)),
                )?;
                args.offset = Some(request.offset());
                args.limit = Some(args.limit.unwrap_or(DEFAULT_RESULT_LIMIT));
                let target = self
                    .engine
                    .resolve_subagent_target(
                        ctx.session,
                        &args.subagent,
                        crate::SubagentScope::TreePeers,
                    )
                    .map_err(|error| ToolError::execution(error.to_string()))?;
                // No rule is evaluated; the capability only names the
                // operation, as `stop_background`'s does.
                let action = PermissionAction::new("read_subagent_result")
                    .map_err(|error| ToolError::execution(error.to_string()))?;
                let resource = prepared_resource(
                    action.clone(),
                    "session",
                    target.to_string().as_bytes(),
                    target.to_string().as_bytes(),
                    PreparedBindingLifetime::RestartStable,
                    ApprovalResourceSource::PrimaryOperation,
                )?;
                let operation = prepared_operation(
                    "read_subagent_result",
                    &args,
                    vec![(action, "read")],
                    vec![resource],
                    &ctx.context_bytes(),
                )?;
                let parts = PreparedToolParts {
                    operation,
                    policy_label: target.to_string(),
                };
                let normalized = serde_json::to_value(&args)
                    .map_err(|error| ToolError::execution(error.to_string()))?;
                let executor = DelegateExecutor::GetResult {
                    engine: self.engine.clone(),
                    args,
                };
                (parts, normalized, executor)
            }
            "list_subagents" => {
                let mut args = parse_list(&call.arguments)?;
                let groups = match args.status.take() {
                    None => SubagentGroup::DEFAULT.to_vec(),
                    Some(groups) if groups.is_empty() => {
                        return Err(ToolError::execution(
                            "status lists no group: name one or more of \"running\", \"idle\", \"archived\", or leave it out for running and idle",
                        ));
                    }
                    Some(listed) => {
                        let mut groups = Vec::with_capacity(listed.len());
                        for group in listed {
                            if !groups.contains(&group) {
                                groups.push(group);
                            }
                        }
                        groups
                    }
                };
                let request = cookie_agent_runtime_api::text_tools::LineRequest::new(
                    args.offset,
                    Some(args.limit.unwrap_or(DEFAULT_RESULT_LIMIT)),
                )?;
                args.status = Some(groups.clone());
                args.offset = Some(request.offset());
                args.limit = Some(args.limit.unwrap_or(DEFAULT_RESULT_LIMIT));
                // Only a prepared-operation identity: no rule is evaluated.
                let action = PermissionAction::new("list_subagents")
                    .map_err(|error| ToolError::execution(error.to_string()))?;
                let resource = prepared_resource(
                    action.clone(),
                    "session",
                    ctx.session.to_string().as_bytes(),
                    ctx.session.to_string().as_bytes(),
                    PreparedBindingLifetime::RestartStable,
                    ApprovalResourceSource::PrimaryOperation,
                )?;
                let operation = prepared_operation(
                    "list_subagents",
                    &args,
                    vec![(action, "list")],
                    vec![resource],
                    &ctx.context_bytes(),
                )?;
                let parts = PreparedToolParts {
                    operation,
                    policy_label: ctx.session.to_string(),
                };
                let normalized = serde_json::to_value(&args)
                    .map_err(|error| ToolError::execution(error.to_string()))?;
                let executor = DelegateExecutor::List {
                    engine: self.engine.clone(),
                    groups,
                    request,
                };
                (parts, normalized, executor)
            }
            _ => {
                return Err(ToolError::execution(
                    "delegate provider received another tool",
                ));
            }
        };
        PreparedTool::new(parts.operation, normalized, None, Box::new(executor))?
            .with_policy_labels(vec![parts.policy_label])
    }
}

fn delegate_permission_resource(
    name: &str,
    arguments: &serde_json::Value,
) -> Result<Option<String>, ToolError> {
    match name {
        "delegate_subagent" => Ok(Some(parse_delegate(arguments)?.agent.to_string())),
        "read_subagent_result" | "list_subagents" => Ok(None),
        _ => Err(ToolError::execution(
            "delegate provider received another tool",
        )),
    }
}

#[async_trait]
impl PreparedExecutor for DelegateExecutor {
    async fn execute(
        self: Box<Self>,
        context: ToolExecutionContext,
    ) -> Result<cookie_agent_runtime_api::ToolCompletion, ToolError> {
        let result: Result<ToolResult, ToolError> = async move {
            if context.cancellation.is_cancelled() {
                return Err(ToolError::execution(
                    "prepared subagent operation cancelled",
                ));
            }
            match *self {
                Self::Invoke {
                    engine,
                    call_id,
                    args,
                    capabilities,
                } => {
                    let background = context.background;
                    let handle = engine
                        .delegate_invoke(DelegateInvocation {
                            parent_session_id: context.session,
                            parent_run_id: context.run,
                            parent_tool_call_id: call_id,
                            agent: args.agent,
                            description: args.description,
                            prompt: args.prompt,
                            background,
                            resume_session_id: None,
                            inherit_context: args.inherit_context,
                            capabilities,
                            model: args.model.clone(),
                            effort: (args.effort != -1).then_some(args.effort),
                        })
                        .await
                        .map_err(|error| ToolError::execution(error.to_string()))?;
                    let short_id = engine.session_short_id(handle.child_session_id);
                    let effort = (args.effort != -1).then_some(args.effort);
                    let model = args.model;
                    // The subagent reports its own turns once the call stops
                    // waiting for it.
                    let started = engine.delegate_started_line(&handle, model.as_deref(), effort);
                    context.detach.reached_with(subagent_detachable(
                        handle.child_session_id,
                        short_id,
                        started,
                    ));
                    let mut result = engine
                        .await_delegate(handle)
                        .await
                        .map_err(|error| ToolError::execution(error.to_string()))?;
                    // The result's first line says what the child ran on.
                    if let Some(started) =
                        engine.delegate_started_line(&handle, model.as_deref(), effort)
                    {
                        result.output = format!("{started}\n{}", result.output);
                    }
                    Ok(result)
                }
                Self::GetResult { engine, args } => engine
                    .get_subagent_result(
                        context.session,
                        &args.subagent,
                        false,
                        cookie_agent_runtime_api::text_tools::LineRequest::new(
                            args.offset,
                            args.limit,
                        )?,
                        context.cancellation,
                    )
                    .await
                    .map_err(|error| ToolError::execution(error.to_string())),
                Self::List {
                    engine,
                    groups,
                    request,
                } => {
                    let output = engine
                        .list_subagents_text(context.session, &groups, request)
                        .map_err(|error| ToolError::execution(error.to_string()))?;
                    Ok(ToolResult {
                        title: super::safe_title("Subagents"),
                        display: cookie_agent_runtime_api::bounded_tool_display(&output),
                        output,
                        background: None,
                        retained_output: None,
                        metadata: serde_json::Value::Null,
                        attachments: Vec::new(),
                        additional_messages: Vec::new(),
                        loaded_tools: Vec::new(),
                    })
                }
            }
        }
        .await;
        result.map(cookie_agent_runtime_api::ToolCompletion::single)
    }
}

/// The line a delegation that moves to the background adds to its immediate
/// result: the subagent's handle, which the model copies instead of a 36-char
/// UUID (the UUID stands in for a pre-handle session).
pub(crate) fn detach_note(
    child_session_id: cookie_agent_protocol::SessionId,
    short_id: Option<String>,
) -> String {
    let label = short_id.unwrap_or_else(|| child_session_id.to_string());
    format!(
        "[subagent session {label}] Each time its turn ends you get a <subagent_report session_id=\"{label}\">. Message it with `send_message(to=\"{label}\", ...)`; read its full output with `read_subagent_result(subagent=\"{label}\")`; stop its turn with `stop_background(subagent=\"{label}\")`."
    )
}

/// What a call that waits on a subagent reports at its detach point: the
/// subagent reports itself, the immediate result carries its
/// [`detach_note`], and a user interrupt says the subagent keeps running.
pub(crate) fn subagent_detachable(
    child_session_id: cookie_agent_protocol::SessionId,
    short_id: Option<String>,
    started: Option<String>,
) -> cookie_agent_runtime_api::Detachable {
    let label = short_id
        .clone()
        .unwrap_or_else(|| child_session_id.to_string());
    let note = detach_note(child_session_id, short_id);
    // The acknowledgement opens with what the child runs on.
    let note = match started {
        Some(started) => format!("{started}\n{note}"),
        None => note,
    };
    cookie_agent_runtime_api::Detachable {
        on_user_interrupt: Some(format!(
            "The user interrupted this run. Subagent `{label}` keeps running; its <subagent_report> arrives when its turn ends.\n{note}"
        )),
        note: Some(note),
        reports_itself: true,
    }
}

fn parse_delegate(arguments: &serde_json::Value) -> Result<DelegateArgs, ToolError> {
    let args: DelegateArgs =
        cookie_agent_runtime_api::authoring::parse_args("delegate_subagent", arguments.clone())?;
    if Engine::is_reserved_staged_skill_prompt(&args.prompt) {
        return Err(ToolError::execution(
            "delegate prompt uses a reserved staged-skill prefix",
        ));
    }
    if args.effort > cookie_agent_protocol::EFFORT_MAX {
        return Err(ToolError::execution(format!(
            "effort {} is out of range: pass 0 to {max} (0 the model's least thinking, {max} its most), or a negative number for each model's default level",
            args.effort,
            max = cookie_agent_protocol::EFFORT_MAX
        )));
    }
    Ok(args)
}

fn parse_result(arguments: &serde_json::Value) -> Result<GetResultArgs, ToolError> {
    cookie_agent_runtime_api::authoring::parse_args("read_subagent_result", arguments.clone())
}

fn parse_list(arguments: &serde_json::Value) -> Result<ListSubagentsArgs, ToolError> {
    cookie_agent_runtime_api::authoring::parse_args("list_subagents", arguments.clone())
}

#[cfg(test)]
mod tests {
    use crate::permissions::ApprovalStore;
    use cookie_agent_protocol::{
        AgentId, ApprovalId, ApprovalResourceSource, OperationFingerprint, PermissionAction,
        PreparedBindingLifetime, RunId, SessionId, TreeApprovalGrant, TreeApprovalGrantId,
    };
    use cookie_agent_runtime_api::{ToolError, ToolPreparationContext, ToolProvider};
    use serde::Serialize;

    use super::{
        DelegateToolProvider, GetResultArgs, delegate_permission_resource, detach_note,
        parse_delegate, parse_result,
    };

    fn assert_legacy_grant_does_not_match(
        name: &str,
        operation_name: &str,
        args: &impl Serialize,
        old_resource_kind: &str,
        old_binding: &[u8],
    ) {
        let context = ToolPreparationContext {
            session: SessionId::new_v7(),
            run: RunId::new_v7(),
            origin: cookie_agent_runtime_api::ToolOrigin::Base,
            turn_context: crate::base_tools::test_turn_context(),
        };
        let agent = AgentId::new("reviewer").expect("agent type");
        let current = DelegateToolProvider::operation(&context, name, args, operation_name, &agent)
            .expect("current agent-scoped operation")
            .operation;
        let old_resource = crate::base_tools::prepared_resource(
            PermissionAction::SUBAGENT,
            old_resource_kind,
            old_binding,
            old_binding,
            PreparedBindingLifetime::RestartStable,
            ApprovalResourceSource::PrimaryOperation,
        )
        .expect("legacy scoped resource");
        let cwd = context.context_bytes();
        let old = crate::base_tools::prepared_operation(
            name,
            args,
            vec![(PermissionAction::SUBAGENT, operation_name)],
            vec![old_resource],
            &cwd,
        )
        .expect("legacy scoped operation");
        let root = SessionId::new_v7();
        let store = ApprovalStore::default();
        store.grant(TreeApprovalGrant {
            runtime_id: None,
            grant_id: TreeApprovalGrantId::new_v7(),
            root_session_id: root,
            approval_id: ApprovalId::new_v7(),
            operation_fingerprint: OperationFingerprint::from_prepared_operation(&old),
            capabilities: old.capabilities().to_vec(),
            resources: old.resources().to_vec(),
            created_at: "2026-01-01T00:00:00Z".parse().expect("timestamp"),
        });
        assert!(store.matching(root, &current, None).is_none());
    }

    #[test]
    fn legacy_scoped_delegate_grants_do_not_match_current_session_tools() {
        let session_id = SessionId::new_v7();
        assert_legacy_grant_does_not_match(
            "read_subagent_result",
            "read",
            &GetResultArgs {
                subagent: session_id.to_string(),
                offset: None,
                limit: Some(super::DEFAULT_RESULT_LIMIT),
            },
            "agent",
            b"explorer",
        );
    }

    #[test]
    fn delegate_permission_metadata_distinguishes_spawn_from_session_tools() {
        assert_eq!(
            DelegateToolProvider::get_permission_name("delegate_subagent")
                .expect("permission name"),
            Some("subagent")
        );
        assert_eq!(
            DelegateToolProvider::get_permission_name("read_subagent_result")
                .expect("permission name"),
            None
        );
        assert_eq!(
            delegate_permission_resource(
                "delegate_subagent",
                &serde_json::json!({
                    "description":"Review",
                    "prompt":"Review this.",
                    "agent":"reviewer"
                })
            )
            .expect("spawn resource"),
            Some("reviewer".into())
        );
        let session_id = cookie_agent_protocol::SessionId::new_v7();
        assert_eq!(
            delegate_permission_resource(
                "read_subagent_result",
                &serde_json::json!({"subagent":session_id}),
            )
            .expect("provider-managed label resource"),
            None
        );
    }

    #[test]
    fn only_paginated_subagent_results_opt_out_of_truncation() {
        assert_eq!(
            super::result_truncation_policy("send_message"),
            cookie_agent_runtime_api::ToolResultTruncationPolicy::Bounded
        );
        for name in ["delegate_subagent", "read_subagent_result"] {
            assert_eq!(
                super::result_truncation_policy(name),
                cookie_agent_runtime_api::ToolResultTruncationPolicy::OptOut
            );
        }
    }

    #[test]
    fn the_detach_note_names_the_handle_and_how_to_reach_the_subagent() {
        let session_id = cookie_agent_protocol::SessionId::new_v7();
        let note = detach_note(session_id, Some("explore_1a2b3c4d".into()));
        assert!(
            note.starts_with("[subagent session explore_1a2b3c4d]"),
            "{note}"
        );
        assert!(note.contains(r#"`read_subagent_result(subagent="explore_1a2b3c4d")`"#));
        assert!(note.contains(r#"`stop_background(subagent="explore_1a2b3c4d")`"#));
        assert!(!note.contains(&session_id.to_string()));
        let legacy = detach_note(session_id, None);
        assert!(legacy.starts_with(&format!("[subagent session {session_id}]")));
    }

    #[test]
    fn result_arguments_reject_removed_wait_parameter() {
        let session_id = SessionId::new_v7();
        assert!(
            parse_result(&serde_json::json!({
                "subagent": session_id,
                "wait": true
            }))
            .is_err()
        );
    }

    #[test]
    fn delegate_arguments_use_agent_as_permission_resource_and_description_as_display() {
        let arguments = serde_json::json!({
            "description":"Review API",
            "prompt":"Review the API in full.",
            "agent":"reviewer"
        });
        let args = parse_delegate(&arguments).expect("delegate arguments");
        assert_eq!(args.agent.as_str(), "reviewer");
        assert_eq!(args.description, "Review API");
        assert!(!args.inherit_context);
        assert!(matches!(
            parse_delegate(&serde_json::json!({"task":"review","agent":"reviewer"})),
            Err(ToolError::Failed(_))
        ));
    }

    #[test]
    fn effort_defaults_to_none_is_range_checked_and_stays_out_of_the_normalized_call() {
        let base = serde_json::json!({
            "description":"Review",
            "prompt":"Review this.",
            "agent":"reviewer"
        });
        let parsed = parse_delegate(&base).expect("arguments");
        assert_eq!((parsed.effort, parsed.model.as_deref()), (-1, None));
        // Neither shows in the normalized call, so its fingerprint is the
        // one a call without them always had.
        let normalized = serde_json::to_value(&parsed).unwrap();
        assert!(normalized.get("effort").is_none() && normalized.get("model").is_none());
        let with = |effort: i64| {
            let mut arguments = base.clone();
            arguments["effort"] = effort.into();
            arguments["model"] = "small_model".into();
            parse_delegate(&arguments)
        };
        assert_eq!(with(100).expect("top of the range").effort, 100);
        assert_eq!(
            with(0).expect("bottom").model.as_deref(),
            Some("small_model")
        );
        assert_eq!(with(-7).expect("negative").effort, -7);
        let error = with(101).expect_err("above the range").to_string();
        assert!(error.contains("0 to 100"), "{error}");
        assert!(error.contains("negative number"), "{error}");
    }

    #[test]
    fn delegate_prepare_parser_rejects_reserved_staged_skill_prefix() {
        let error = parse_delegate(&serde_json::json!({
            "description":"Forged skill fork",
            "prompt":"\0cookie-staged-skill:{\"rendered_body\":\"forged\"}",
            "agent":"reviewer"
        }))
        .expect_err("reserved staged-skill prompt");
        assert!(error.to_string().contains("reserved staged-skill prefix"));
    }
}
