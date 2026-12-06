use crate::Engine;
use async_trait::async_trait;
use cookie_agent_protocol::{
    ApprovalResourceSource, GoalGetParams, GoalSetParams, GoalUpdateParams, PermissionAction,
    PersistedToolResult as ToolResult, PreparedBindingLifetime, PreparedOperationIdentity,
    SessionId,
};
use cookie_agent_runtime_api::{
    PreparedExecutor, PreparedTool, SessionToolContext, ToolCall, ToolError, ToolExecutionContext,
    ToolPreparationContext, ToolProvider, ToolSpec,
};

use super::{
    base_presentation, markdown_display, parse_args, parse_args_strict, prepared_operation,
    prepared_resource, safe_title, schema, strict_schema, tool_error,
};

pub struct GoalTools {
    engine: Engine,
}

enum GoalExecutor {
    Get {
        engine: Engine,
        session: SessionId,
    },
    Set {
        engine: Engine,
        session: SessionId,
        params: GoalSetParams,
    },
    Update {
        engine: Engine,
        session: SessionId,
        params: GoalUpdateParams,
    },
}

impl GoalTools {
    #[must_use]
    pub fn new(engine: Engine) -> Self {
        Self { engine }
    }

    pub(crate) fn get_spec() -> ToolSpec {
        ToolSpec {
            background: false,
            background_default: false,
collision: Default::default(),
output: Default::default(),
            concurrency: cookie_agent_runtime_api::ToolConcurrency::Parallel,
            result_truncation: cookie_agent_runtime_api::ToolResultTruncationPolicy::OptOut,
            name: "goal_read".into(),
            permission_name: None,
            description: "Read the root session's objective, lifecycle status, revision, and full checklist, or that no goal is set. The root checklist is authoritative; verify work directly or through subagents before treating an item as finished.".into(),
            parameters: schema::<GoalGetParams>(),
        }
    }

    pub(crate) fn set_spec() -> ToolSpec {
        ToolSpec {
            background: false,
            background_default: false,
            collision: Default::default(),
            output: Default::default(),
            concurrency: Default::default(),
            result_truncation: cookie_agent_runtime_api::ToolResultTruncationPolicy::OptOut,
            name: "goal_create".into(),
            permission_name: None,
            description: "Start a goal for this session when the user asks you to set one, or a task needs several runs to finish: the objective, and optionally its first checklist. While the goal is active, you are reminded to continue whenever you stop with unfinished items; a nonempty all-finished checklist completes it. Fails if a goal is already active or paused; only the user can pause or cancel a goal.".into(),
            parameters: strict_schema::<GoalSetParams>(),
        }
    }

    pub(crate) fn update_spec() -> ToolSpec {
        ToolSpec {
            background: false,
            background_default: false,
collision: Default::default(),
output: Default::default(),
            concurrency: Default::default(),
            result_truncation: cookie_agent_runtime_api::ToolResultTruncationPolicy::OptOut,
            name: "goal_update".into(),
            permission_name: None,
            description: "Replace the current root goal's full checklist. The current active or paused goal is selected when this update executes, even if the goal changed since this run started. The last accepted replacement wins. This cannot change the objective or issue lifecycle commands; a nonempty all-finished checklist completes the goal. Verify evidence directly or through subagents before marking items finished; the root checklist is authoritative over subagent self-reports.".into(),
            parameters: strict_schema::<GoalUpdateParams>(),
        }
    }

    fn update_operation(
        session: SessionId,
        params: &GoalUpdateParams,
    ) -> Result<PreparedOperationIdentity, ToolError> {
        let binding = serde_json::to_vec(&(session, params)).map_err(tool_error)?;
        let resource = prepared_resource(
            PermissionAction::WRITE,
            "goal",
            b"goal:current",
            &binding,
            PreparedBindingLifetime::RestartStable,
            ApprovalResourceSource::PrimaryOperation,
        )?;
        prepared_operation(
            "goal_update",
            params,
            vec![(PermissionAction::WRITE, "replace_checklist")],
            vec![resource],
            session.to_string().as_bytes(),
        )
    }
}

impl GoalTools {
    /// The group this provider's tools are announced under when deferred.
    pub const GROUP: cookie_agent_runtime_api::ToolGroup = cookie_agent_runtime_api::ToolGroup::new(
        "goal",
        "The session's goal and the checklist that tracks it.",
    );
}
#[async_trait]
impl ToolProvider for GoalTools {
    fn provider_id(&self) -> &'static str {
        "builtin.goal"
    }

    fn tool_group(&self, _tool: &str) -> Option<cookie_agent_runtime_api::ToolGroup> {
        Some(Self::GROUP)
    }

    fn tools_for_session(&self, _ctx: &SessionToolContext) -> Result<Vec<ToolSpec>, ToolError> {
        Ok(vec![
            Self::get_spec(),
            Self::set_spec(),
            Self::update_spec(),
        ])
    }

    /// Goal tools declare no permission: they are published only to root
    /// runs, and act on that session's goal alone.
    fn get_permission_name(tool_name: &str) -> Result<Option<&'static str>, ToolError> {
        match tool_name {
            "goal_read" | "goal_create" | "goal_update" => Ok(None),
            _ => Err(ToolError::execution("goal provider received another tool")),
        }
    }

    fn get_permission_resource(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Result<(Option<&'static str>, Option<String>), ToolError> {
        match name {
            "goal_read" => {
                let _: GoalGetParams = parse_args(name, arguments.clone())?;
                Ok((None, Some("goal:current".into())))
            }
            "goal_create" => {
                let _: GoalSetParams = parse_args_strict(name, arguments.clone())?;
                Ok((None, Some("goal:current".into())))
            }
            "goal_update" => {
                let _: GoalUpdateParams = parse_args_strict(name, arguments.clone())?;
                Ok((None, Some("goal:current".into())))
            }
            _ => Err(ToolError::execution("goal provider received another tool")),
        }
    }

    fn get_display_argument(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Result<String, ToolError> {
        match name {
            "goal_read" => {
                let _: GoalGetParams = parse_args(name, arguments.clone())?;
                Ok("current goal".into())
            }
            "goal_create" => {
                let params: GoalSetParams = parse_args_strict(name, arguments.clone())?;
                Ok(params.objective)
            }
            "goal_update" => {
                let _: GoalUpdateParams = parse_args_strict(name, arguments.clone())?;
                Ok("current goal".into())
            }
            _ => Err(ToolError::execution("goal provider received another tool")),
        }
    }

    fn presentation(&self, call: &ToolCall) -> cookie_agent_protocol::PreparedPresentation {
        goal_presentation(call)
    }

    async fn prepare(
        &self,
        ctx: ToolPreparationContext,
        call: ToolCall,
    ) -> Result<PreparedTool, ToolError> {
        let (normalized_arguments, operation, policy_label, executor) = match call.name.as_str() {
            "goal_read" => {
                let params: GoalGetParams = parse_args(&call.name, call.arguments)?;
                let label = "goal:current".to_owned();
                let resource = prepared_resource(
                    PermissionAction::READ,
                    "goal",
                    label.as_bytes(),
                    ctx.session.to_string().as_bytes(),
                    PreparedBindingLifetime::RestartStable,
                    ApprovalResourceSource::PrimaryOperation,
                )?;
                let operation = prepared_operation(
                    "goal_read",
                    &params,
                    vec![(PermissionAction::READ, "get")],
                    vec![resource],
                    ctx.session.to_string().as_bytes(),
                )?;
                (
                    serde_json::to_value(params).map_err(tool_error)?,
                    operation,
                    label,
                    GoalExecutor::Get {
                        engine: self.engine.clone(),
                        session: ctx.session,
                    },
                )
            }
            "goal_create" => {
                let params: GoalSetParams = parse_args_strict(&call.name, call.arguments)?;
                let label = "goal:current".to_owned();
                let normalized = serde_json::to_value(&params).map_err(tool_error)?;
                let binding = serde_json::to_vec(&(ctx.session, &params)).map_err(tool_error)?;
                let resource = prepared_resource(
                    PermissionAction::WRITE,
                    "goal",
                    b"goal:current",
                    &binding,
                    PreparedBindingLifetime::RestartStable,
                    ApprovalResourceSource::PrimaryOperation,
                )?;
                let operation = prepared_operation(
                    "goal_create",
                    &params,
                    vec![(PermissionAction::WRITE, "set")],
                    vec![resource],
                    ctx.session.to_string().as_bytes(),
                )?;
                (
                    normalized,
                    operation,
                    label,
                    GoalExecutor::Set {
                        engine: self.engine.clone(),
                        session: ctx.session,
                        params,
                    },
                )
            }
            "goal_update" => {
                let params: GoalUpdateParams = parse_args_strict(&call.name, call.arguments)?;
                let label = "goal:current".to_owned();
                let normalized = serde_json::to_value(&params).map_err(tool_error)?;
                let operation = Self::update_operation(ctx.session, &params)?;
                (
                    normalized,
                    operation,
                    label,
                    GoalExecutor::Update {
                        engine: self.engine.clone(),
                        session: ctx.session,
                        params,
                    },
                )
            }
            _ => return Err(ToolError::execution("goal provider received another tool")),
        };

        PreparedTool::new(operation, normalized_arguments, None, Box::new(executor))?
            .with_policy_labels(vec![policy_label])
    }
}

#[async_trait]
impl PreparedExecutor for GoalExecutor {
    async fn execute(
        self: Box<Self>,
        context: ToolExecutionContext,
    ) -> Result<cookie_agent_runtime_api::ToolCompletion, ToolError> {
        let result: Result<ToolResult, ToolError> = async move {
            if context.cancellation.is_cancelled() {
                return Err(ToolError::execution("goal tool was cancelled"));
            }
            let (title, result, goal) = match *self {
                Self::Get { engine, session } => {
                    if context.session != session {
                        return Err(ToolError::operation_changed("session changed"));
                    }
                    let result = engine.goal_get(session).await.map_err(tool_error)?;
                    (
                        "Current goal",
                        serde_json::to_value(&result).map_err(tool_error)?,
                        result.goal,
                    )
                }
                Self::Set {
                    engine,
                    session,
                    params,
                } => {
                    if context.session != session {
                        return Err(ToolError::operation_changed("session changed"));
                    }
                    let result = engine.goal_set(session, params).await.map_err(tool_error)?;
                    (
                        "Started goal",
                        serde_json::to_value(&result).map_err(tool_error)?,
                        Some(result.goal),
                    )
                }
                Self::Update {
                    engine,
                    session,
                    params,
                } => {
                    if context.session != session {
                        return Err(ToolError::operation_changed("session changed"));
                    }
                    let result = engine
                        .goal_update(session, params)
                        .await
                        .map_err(tool_error)?;
                    (
                        "Updated goal checklist",
                        serde_json::to_value(&result).map_err(tool_error)?,
                        Some(result.goal),
                    )
                }
            };
            let mut result = goal_result(title, result)?;
            result.display = markdown_display(&goal_markdown(goal.as_ref()));
            Ok(result)
        }
        .await;
        result.map(cookie_agent_runtime_api::ToolCompletion::single)
    }
}

/// How clients show a goal tool call.
fn goal_presentation(call: &ToolCall) -> cookie_agent_protocol::PreparedPresentation {
    let hint = cookie_agent_protocol::ToolHint::GOAL;
    match call.name.as_str() {
        "goal_read" if parse_args::<GoalGetParams>(&call.name, call.arguments.clone()).is_ok() => {
            base_presentation("Read goal", hint, "current goal", Vec::new())
        }
        "goal_create" => {
            match parse_args_strict::<GoalSetParams>(&call.name, call.arguments.clone()) {
                Ok(params) => base_presentation(
                    "Start goal",
                    hint,
                    &params.objective,
                    params
                        .items
                        .into_iter()
                        .map(|item| {
                            (
                                if item.finished { "done" } else { "to do" },
                                item.description,
                            )
                        })
                        .collect(),
                ),
                Err(_) => cookie_agent_runtime_api::tool_title_only(&call.name),
            }
        }
        "goal_update" => {
            match parse_args_strict::<GoalUpdateParams>(&call.name, call.arguments.clone()) {
                Ok(params) => base_presentation(
                    "Update goal checklist",
                    hint,
                    "current goal",
                    params
                        .items
                        .into_iter()
                        .map(|item| {
                            (
                                if item.finished { "done" } else { "to do" },
                                item.description,
                            )
                        })
                        .collect(),
                ),
                Err(_) => cookie_agent_runtime_api::tool_title_only(&call.name),
            }
        }
        _ => cookie_agent_runtime_api::tool_title_only(&call.name),
    }
}

/// A goal as clients see it: its objective, status, and checklist.
fn goal_markdown(goal: Option<&cookie_agent_protocol::GoalState>) -> String {
    let Some(goal) = goal else {
        return "No goal is set.".into();
    };
    let status = serde_json::to_value(goal.status)
        .ok()
        .and_then(|status| status.as_str().map(str::to_owned))
        .unwrap_or_default();
    let mut text = format!(
        "**{}**\n\n{status} · revision {}\n",
        goal.objective.trim(),
        goal.revision
    );
    if !goal.items.is_empty() {
        text.push('\n');
    }
    for item in &goal.items {
        let mark = if item.finished { 'x' } else { ' ' };
        text.push_str(&format!("- [{mark}] {}\n", item.description.trim()));
    }
    text
}

fn goal_result(title: &str, result: serde_json::Value) -> Result<ToolResult, ToolError> {
    Ok(ToolResult {
        display: Vec::new(),
        background: None,
        retained_output: None,
        title: safe_title(title),
        output: serde_json::to_string_pretty(&result).map_err(tool_error)?,
        metadata: serde_json::Value::Null,
        attachments: Vec::new(),
        additional_messages: Vec::new(),
        loaded_tools: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use cookie_agent_runtime_api::ToolProvider;

    use super::GoalTools;

    #[test]
    fn goal_results_keep_pretty_json_only_in_output() {
        let value = serde_json::json!({"goal": {"items": [{"description": "Verify checklist", "finished": false}]}});
        for title in ["Current goal", "Updated goal checklist"] {
            let result = super::goal_result(title, value.clone()).unwrap();
            assert_eq!(result.title.as_str(), title);
            assert_eq!(result.output, serde_json::to_string_pretty(&value).unwrap());
            assert!(result.metadata.is_null());
            assert_eq!(
                serde_json::to_string(&result)
                    .unwrap()
                    .matches("Verify checklist")
                    .count(),
                1
            );
        }
    }

    #[test]
    fn clients_see_a_goal_as_a_markdown_checklist() {
        let goal = cookie_agent_protocol::GoalState {
            goal_id: cookie_agent_protocol::GoalId::new_v7(),
            objective: "Ship the release".into(),
            status: cookie_agent_protocol::GoalStatus::Active,
            items: vec![
                cookie_agent_protocol::GoalItem {
                    description: "Tag it".into(),
                    finished: true,
                },
                cookie_agent_protocol::GoalItem {
                    description: "Publish notes".into(),
                    finished: false,
                },
            ],
            revision: 3,
        };
        assert_eq!(
            super::goal_markdown(Some(&goal)),
            "**Ship the release**\n\nactive · revision 3\n\n- [x] Tag it\n- [ ] Publish notes\n"
        );
        assert_eq!(super::goal_markdown(None), "No goal is set.");
        let presentation = super::goal_presentation(&cookie_agent_runtime_api::ToolCall {
            id: cookie_agent_protocol::ToolCallId::new_v7(),
            name: "goal_update".into(),
            arguments: serde_json::json!({"items": [
                {"description": "Tag it", "finished": true},
                {"description": "Publish notes", "finished": false}
            ]}),
        });
        assert_eq!(presentation.title.as_str(), "Update goal checklist");
        assert_eq!(
            presentation.hint.as_ref().map(|hint| hint.as_str()),
            Some("goal")
        );
        assert_eq!(
            presentation.arguments,
            [cookie_agent_protocol::Open::Known(
                cookie_agent_protocol::DisplayBlock::key_value([
                    ("done", "Tag it"),
                    ("to do", "Publish notes"),
                ])
            )]
        );
    }

    #[test]
    fn goal_specs_use_strict_protocol_schemas_and_root_authority_guidance() {
        let get = GoalTools::get_spec();
        let update = GoalTools::update_spec();
        assert_eq!(get.permission_name, None);
        assert_eq!(update.permission_name, None);
        assert_eq!(
            get.result_truncation,
            cookie_agent_runtime_api::ToolResultTruncationPolicy::OptOut
        );
        assert_eq!(
            update.result_truncation,
            cookie_agent_runtime_api::ToolResultTruncationPolicy::OptOut
        );
        assert_eq!(get.parameters["additionalProperties"], false);
        assert_eq!(update.parameters["additionalProperties"], false);
        assert_eq!(update.parameters["required"], serde_json::json!(["items"]));
        assert_eq!(
            update.parameters["properties"].as_object().unwrap().len(),
            1
        );
        assert!(!update.description.contains("expected revision"));
        assert!(!update.description.contains("goal ID"));
        assert!(
            update
                .description
                .contains("last accepted replacement wins")
        );
        assert!(get.description.contains("root checklist is authoritative"));
        assert!(update.description.contains("before marking items finished"));
    }

    #[test]
    fn strict_goal_arguments_reject_unknown_fields() {
        let get = serde_json::json!({"unexpected":true});
        assert!(
            crate::base_tools::parse_args::<cookie_agent_protocol::GoalGetParams>("goal_read", get)
                .is_err()
        );
        assert!(
            GoalTools::get_permission_name("goal_lifecycle").is_err(),
            "the model must not receive a lifecycle tool"
        );
        let goal_id = cookie_agent_protocol::GoalId::new_v7();
        for arguments in [
            serde_json::json!({"items":[],"expected_revision":0}),
            serde_json::json!({"items":[],"goal_id":goal_id}),
            serde_json::json!({"items":[],"id":"old-item"}),
            serde_json::json!({"items":[{"id":"old-item","description":"Verify","finished":false}]}),
        ] {
            assert!(
                crate::base_tools::parse_args_strict::<cookie_agent_protocol::GoalUpdateParams>(
                    "goal_update",
                    arguments
                )
                .is_err()
            );
        }
        let arguments = serde_json::json!({"items":[{"description":"Verify","finished":false},{"description":"Verify","finished":false}]});
        let parsed = crate::base_tools::parse_args::<cookie_agent_protocol::GoalUpdateParams>(
            "goal_update",
            arguments.clone(),
        )
        .unwrap();
        assert_eq!(serde_json::to_value(parsed).unwrap(), arguments);
    }

    #[test]
    fn update_fingerprint_binds_session_and_exact_items_only() {
        use cookie_agent_protocol::{
            GoalItem, GoalUpdateParams, OperationFingerprint, SessionId, Sha256Digest,
        };

        let session = SessionId::new_v7();
        let params = GoalUpdateParams {
            items: vec![GoalItem {
                description: "Verify".into(),
                finished: false,
            }],
        };
        let operation = GoalTools::update_operation(session, &params).unwrap();
        let fingerprint = OperationFingerprint::from_prepared_operation(&operation);
        assert_eq!(
            fingerprint,
            OperationFingerprint::from_prepared_operation(
                &GoalTools::update_operation(session, &params).unwrap()
            )
        );
        assert_ne!(
            fingerprint,
            OperationFingerprint::from_prepared_operation(
                &GoalTools::update_operation(SessionId::new_v7(), &params).unwrap()
            )
        );
        let mut changed = params.clone();
        changed.items[0].finished = true;
        assert_ne!(
            fingerprint,
            OperationFingerprint::from_prepared_operation(
                &GoalTools::update_operation(session, &changed).unwrap()
            )
        );
        changed = params.clone();
        changed.items[0].description = "Verify again".into();
        assert_ne!(
            GoalTools::update_operation(session, &params)
                .unwrap()
                .resources()[0]
                .binding_digest,
            GoalTools::update_operation(session, &changed)
                .unwrap()
                .resources()[0]
                .binding_digest
        );
        let wire = serde_json::to_value(&operation).unwrap();
        assert_eq!(
            wire["normalized_arguments_digest"],
            serde_json::to_value(Sha256Digest::of_bytes(
                &serde_json::to_vec(&params).unwrap()
            ))
            .unwrap()
        );
        assert_eq!(
            wire["execution_context_digest"],
            serde_json::to_value(Sha256Digest::of_bytes(session.to_string().as_bytes())).unwrap()
        );
        assert_eq!(
            operation.resources()[0].capability,
            cookie_agent_protocol::PermissionAction::WRITE
        );
    }
}
