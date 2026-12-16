use crate::{
    AgentMessageInvocation, AgentRecipientState, Engine, MESSAGE_INVALID_ARGUMENTS, SubagentScope,
};
use async_trait::async_trait;
use cookie_agent_protocol::{
    PermissionAction, PersistedToolResult as ToolResult, ProducerDeliveryMode, SessionId,
};
use cookie_agent_runtime_api::{
    PreparedExecutor, PreparedTool, SessionToolContext, ToolCall, ToolCompletion, ToolError,
    ToolExecutionContext, ToolPreparationContext, ToolProvider, ToolSpec,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{base_presentation, prepared_operation, prepared_resource, safe_title};

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
struct MessageArgs {
    /// The agent to message, by its session ID: such as `explore_1a2b3c4d`
    /// for an agent of your session tree, or the full UUID of any session.
    to: String,
    /// The message, not empty. It joins the recipient's current turn, or
    /// starts one when it is idle.
    #[schemars(length(min = 1))]
    content: String,
}

pub struct MessageToolProvider {
    engine: Engine,
}

impl MessageToolProvider {
    #[must_use]
    pub fn new(engine: Engine) -> Self {
        Self { engine }
    }

    /// The frozen `send_message` surface. The recipient argument is `to`; there
    /// is deliberately no compatibility alias for the earlier
    /// `recipient_session_id` name, which would otherwise be frozen into every
    /// normalized-arguments record this call produces.
    pub(crate) fn spec() -> ToolSpec {
        ToolSpec {
            background: false,
            background_default: false,
            collision: Default::default(),
            output: Default::default(),
            concurrency: cookie_agent_runtime_api::ToolConcurrency::Parallel,
            result_truncation: cookie_agent_runtime_api::ToolResultTruncationPolicy::Bounded,
            name: "send_message".into(),
            permission_name: Some("message".into()),
            description: "Send a message to another agent, such as one of your subagents: it joins the agent's current turn, or starts a turn when the agent is idle, so a finished subagent takes follow-up work this way.".into(),
            parameters: cookie_agent_runtime_api::authoring::schema::<MessageArgs>(),
        }
    }

    /// Parses one call, mapping every malformed shape onto a stable code, with
    /// a detail naming the member at fault that this tool writes itself: the
    /// text a sending model sees never depends on serde's message formatting.
    fn parse(args: &serde_json::Value) -> Result<MessageArgs, ToolError> {
        let invalid =
            |detail: String| ToolError::execution(format!("{MESSAGE_INVALID_ARGUMENTS}: {detail}"));
        let Some(members) = args.as_object() else {
            return Err(invalid("the arguments must be an object".into()));
        };
        match cookie_agent_protocol::strict::check_command_params::<MessageArgs>(args) {
            Err(error @ cookie_agent_protocol::strict::CommandDecodeError::UnknownField { .. }) => {
                return Err(invalid(error.to_string()));
            }
            Err(
                cookie_agent_protocol::strict::CommandDecodeError::UnknownVariant { .. }
                | cookie_agent_protocol::strict::CommandDecodeError::Invalid(_),
            )
            | Ok(()) => {}
        }
        for member in ["to", "content"] {
            match members.get(member) {
                None => return Err(invalid(format!("missing `{member}`"))),
                Some(value) if !value.is_string() => {
                    return Err(invalid(format!("`{member}` must be a string")));
                }
                Some(_) => {}
            }
        }
        let value: MessageArgs = serde_json::from_value(args.clone())
            .map_err(|_| invalid("`to` and `content` must be strings".into()))?;
        if value.content.trim().is_empty() {
            return Err(ToolError::execution(
                crate::runtime::messaging::api::empty_body_error().to_string(),
            ));
        }
        Ok(value)
    }

    /// Resolves the recipient: a full UUID passes through unchanged and may
    /// name a session in any tree (so the engine's `unknown_session` /
    /// `self_send` guards keep their stable codes); anything else is a handle
    /// resolved within the sender's tree, with the self-repairing
    /// candidate-list error on failure.
    fn resolve_recipient(
        engine: &Engine,
        sender: SessionId,
        reference: &str,
    ) -> Result<SessionId, ToolError> {
        if let Ok(id) = reference.parse::<SessionId>() {
            return Ok(id);
        }
        engine
            .resolve_subagent_target(sender, reference, SubagentScope::TreePeers)
            .map_err(|error| ToolError::execution(error.to_string()))
    }
}

impl MessageToolProvider {
    /// The group this provider's tools are announced under when deferred.
    pub const GROUP: cookie_agent_runtime_api::ToolGroup = cookie_agent_runtime_api::ToolGroup::new(
        "messaging",
        "Messages between agents, in a session tree or across trees.",
    );
}
#[async_trait]
impl ToolProvider for MessageToolProvider {
    fn provider_id(&self) -> &'static str {
        "builtin.message"
    }

    fn tool_group(&self, _tool: &str) -> Option<cookie_agent_runtime_api::ToolGroup> {
        Some(Self::GROUP)
    }

    fn tools_for_session(&self, _ctx: &SessionToolContext) -> Result<Vec<ToolSpec>, ToolError> {
        Ok(vec![Self::spec()])
    }

    fn get_permission_name(_name: &str) -> Result<Option<&'static str>, ToolError> {
        Ok(Some("message"))
    }

    fn get_permission_resource(
        &self,
        _name: &str,
        arguments: &serde_json::Value,
    ) -> Result<(Option<&'static str>, Option<String>), ToolError> {
        let _ = Self::parse(arguments)?;
        Ok((Some("message"), Some("*".into())))
    }

    fn get_display_argument(
        &self,
        _name: &str,
        arguments: &serde_json::Value,
    ) -> Result<String, ToolError> {
        Ok(Self::parse(arguments)?.to.to_string())
    }

    fn presentation(&self, call: &ToolCall) -> cookie_agent_protocol::PreparedPresentation {
        match Self::parse(&call.arguments) {
            Ok(args) => base_presentation(
                &format!("Message {}", args.to),
                cookie_agent_protocol::ToolHint::MESSAGE,
                &args.to,
                vec![("to", args.to.clone()), ("content", args.content)],
            ),
            Err(_) => cookie_agent_runtime_api::tool_title_only(&call.name),
        }
    }

    async fn prepare(
        &self,
        ctx: ToolPreparationContext,
        call: ToolCall,
    ) -> Result<PreparedTool, ToolError> {
        if call.name != "send_message" {
            return Err(ToolError::execution(
                "message provider received another tool",
            ));
        }
        let args = Self::parse(&call.arguments)?;
        let recipient = Self::resolve_recipient(&self.engine, ctx.session, &args.to)?;
        // A recipient that can take no mail is refused before anyone is
        // asked to approve the send.
        self.engine
            .ensure_messageable(ctx.session, recipient)
            .map_err(|error| ToolError::execution(error.to_string()))?;
        let relationship = self
            .engine
            .message_relationship(ctx.session, recipient)
            .map_err(|error| ToolError::execution(error.to_string()))?;
        let cwd = ctx.context_bytes();
        // The resource's kind names the relationship, as an identity may:
        // `*` (a session elsewhere in the tree) may not, so it is `tree`.
        let kind = if relationship == "*" {
            "tree"
        } else {
            relationship
        };
        let operation = prepared_operation(
            "send_message",
            &args,
            vec![(PermissionAction::MESSAGE, relationship)],
            vec![prepared_resource(
                PermissionAction::MESSAGE,
                kind,
                relationship.as_bytes(),
                relationship.as_bytes(),
                cookie_agent_protocol::PreparedBindingLifetime::RestartStable,
                cookie_agent_protocol::ApprovalResourceSource::PrimaryOperation,
            )?],
            &cwd,
        )?;
        let normalized =
            serde_json::to_value(&args).map_err(|error| ToolError::execution(error.to_string()))?;
        PreparedTool::new(
            operation,
            normalized,
            None,
            Box::new(MessageExecutor {
                engine: self.engine.clone(),
                args,
                call_id: call.id,
            }),
        )?
        .with_policy_labels(vec![relationship.into()])
    }
}

struct MessageExecutor {
    engine: Engine,
    args: MessageArgs,
    call_id: cookie_agent_protocol::ToolCallId,
}

#[async_trait]
impl PreparedExecutor for MessageExecutor {
    async fn execute(
        self: Box<Self>,
        context: ToolExecutionContext,
    ) -> Result<ToolCompletion, ToolError> {
        let recipient =
            MessageToolProvider::resolve_recipient(&self.engine, context.session, &self.args.to)?;
        // An archived subagent is unarchived first, always
        // (`docs/site/specs/large-sessions.md` section 3.4).
        let unarchived = self
            .engine
            .unarchive_for_message(recipient, context.session)
            .await
            .map_err(|error| ToolError::execution(error.to_string()))?;
        let handle = self
            .engine
            .send_agent_message(AgentMessageInvocation {
                sender_session_id: context.session,
                sender_run_id: context.run,
                sender_tool_call_id: self.call_id,
                recipient_session_id: recipient,
                body: self.args.content,
                mode: ProducerDeliveryMode::Steer,
            })
            .await
            .map_err(|error| ToolError::execution(error.to_string()))?;
        let mut metadata = serde_json::json!({"message_id": handle.message_id, "recipient_state": handle.recipient_state.as_str()});
        if !unarchived.is_empty() {
            metadata["unarchived"] = serde_json::json!(
                unarchived
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            );
        }
        Ok(ToolCompletion::single(ToolResult {
            display: Vec::new(),
            background: None,
            retained_output: None,
            title: safe_title("Message sent"),
            output: sent_text(&self.args.to, handle.recipient_state, unarchived.len()),
            metadata,
            attachments: Vec::new(),
            additional_messages: Vec::new(),
            loaded_tools: Vec::new(),
        }))
    }
}

/// What a sender reads for a message `to` took: that it was sent, what the
/// recipient does with it, and any unarchiving it took (`unarchived`
/// sessions, the recipient first).
fn sent_text(to: &str, state: AgentRecipientState, unarchived: usize) -> String {
    let mut text = match unarchived {
        0 => String::new(),
        1 => format!("`{to}` was archived; it was unarchived to take the message. "),
        count => format!(
            "`{to}` was archived; it was unarchived to take the message, with the {} subagents below it. ",
            count - 1
        ),
    };
    text.push_str(&match state {
        AgentRecipientState::Running => {
            format!("Sent to `{to}`; it is working and reads the message at its next step.")
        }
        AgentRecipientState::Queued => {
            format!("Sent to `{to}`; it is not working now, and the message starts its next turn.")
        }
        AgentRecipientState::WakingFinished => {
            format!("Sent to `{to}`; it had finished, and the message wakes it for a new turn.")
        }
        AgentRecipientState::NotStarted => format!(
            "Sent to `{to}`; it hasn't started its task yet, and reads the message together \
             with its task when it starts."
        ),
    });
    text
}

#[cfg(test)]
mod tests {
    use cookie_agent_protocol::SessionId;

    use super::{MessageArgs, MessageToolProvider};

    fn arguments(body: &str) -> serde_json::Value {
        serde_json::json!({"to": SessionId::new_v7().to_string(), "content": body})
    }

    /// The execution-message wrapper keeps the stable code verbatim.
    fn rejection(arguments: &serde_json::Value) -> String {
        let rendered = MessageToolProvider::parse(arguments)
            .expect_err("arguments must be rejected")
            .to_string();
        rendered
            .strip_prefix("tool failed: ")
            .unwrap_or(&rendered)
            .to_owned()
    }

    #[test]
    fn surface_addresses_the_recipient_with_to() {
        let spec = MessageToolProvider::spec().parameters;
        assert_eq!(spec["properties"]["to"]["type"], "string");
        assert_eq!(spec["required"], serde_json::json!(["to", "content"]));
        assert_eq!(spec["additionalProperties"], false);
        assert!(spec["properties"].get("recipient_session_id").is_none());
    }

    #[test]
    fn parse_accepts_the_documented_shape() {
        let recipient = SessionId::new_v7();
        let parsed = MessageToolProvider::parse(&serde_json::json!({
            "to": recipient.to_string(),
            "content":"chain start"
        }))
        .expect("valid arguments");
        assert_eq!(parsed.to, recipient.to_string());
        assert_eq!(parsed.content, "chain start");
    }

    #[test]
    fn normalized_arguments_record_the_to_field_only() {
        let recipient = SessionId::new_v7();
        let parsed = MessageToolProvider::parse(&serde_json::json!({
            "to": recipient.to_string(),
            "content":"chain start"
        }))
        .expect("valid arguments");
        let normalized = serde_json::to_value(&parsed).expect("normalized arguments");
        assert_eq!(normalized["to"], recipient.to_string());
        assert!(normalized.get("recipient_session_id").is_none());
    }

    #[test]
    fn every_malformed_shape_reports_one_stable_code() {
        let recipient = SessionId::new_v7();
        for arguments in [
            // The pre-rename argument name is unknown, not an alias.
            &serde_json::json!({"recipient_session_id": recipient.to_string(), "content":"mail"}),
            &serde_json::json!({"content":"missing recipient"}),
            // A non-UUID string is a loose-typed reference the resolver rejects
            // later, not a parse error.
            &serde_json::json!({"to":recipient.to_string(),"content":"mail","extra":true}),
            &serde_json::json!({"to":recipient.to_string(),"content":42}),
            &serde_json::json!({"to":recipient.to_string(),"content":"mail","mode":"later"}),
            &serde_json::json!([]),
        ] {
            let rejection = rejection(arguments);
            assert!(
                rejection.starts_with(&format!("{}: ", crate::MESSAGE_INVALID_ARGUMENTS)),
                "unstable parse error for {arguments}: {rejection}"
            );
        }
    }

    #[test]
    fn a_malformed_call_names_the_member_at_fault() {
        let recipient = SessionId::new_v7().to_string();
        for (arguments, member) in [
            (
                serde_json::json!({"to": recipient, "content": "mail", "extra": true}),
                "`extra`",
            ),
            (serde_json::json!({"content": "mail"}), "`to`"),
            (
                serde_json::json!({"to": recipient, "content": 42}),
                "`content`",
            ),
            (
                serde_json::json!({"to": recipient, "content": "mail", "mode": "later"}),
                "`mode`",
            ),
        ] {
            let rejection = rejection(&arguments);
            assert!(rejection.contains(member), "{arguments}: {rejection}");
        }
    }

    #[test]
    fn blank_bodies_keep_their_own_stable_code() {
        for body in ["", "   ", "\n\t"] {
            let rejection = rejection(&arguments(body));
            assert!(
                rejection.starts_with(&format!("{}: ", crate::MESSAGE_INVALID_BODY)),
                "{rejection}"
            );
            assert!(rejection.contains("`content`"), "{rejection}");
        }
    }

    /// The result says in words what the recipient does with the message,
    /// a different thing for each state, and names it; no state's internal
    /// name reaches the model.
    #[test]
    fn a_sent_message_says_what_the_recipient_does_with_it() {
        let states = [
            crate::AgentRecipientState::Running,
            crate::AgentRecipientState::Queued,
            crate::AgentRecipientState::WakingFinished,
            crate::AgentRecipientState::NotStarted,
        ];
        let texts = states.map(|state| super::sent_text("explore_1a2b3c4d", state, 0));
        for text in &texts {
            assert!(text.contains("`explore_1a2b3c4d`"), "{text}");
            for state in states {
                assert!(!text.contains(state.as_str()), "{text}");
            }
        }
        let distinct = texts.iter().collect::<std::collections::HashSet<_>>();
        assert_eq!(distinct.len(), texts.len(), "{texts:?}");
        let unarchived = super::sent_text("explore_1a2b3c4d", states[0], 3);
        assert!(unarchived.contains("2 subagents"), "{unarchived}");
    }

    #[test]
    fn argument_shape_stays_private_to_the_tool() {
        // The executor forwards `to` as the engine's recipient field; the model
        // never sees that name.
        let normalized = serde_json::to_value(MessageArgs {
            to: SessionId::new_v7().to_string(),
            content: "mail".into(),
        })
        .expect("serializable");
        let mut keys = normalized
            .as_object()
            .expect("object")
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        keys.sort();
        assert_eq!(keys, vec!["content", "to"]);
    }
}
