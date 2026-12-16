//! Agent-to-agent messaging: tree-peer authorization, chain and congestion
//! guards, and durable producer-backed delivery for the `send_message` tool
//! surface.
//!
//! Delivery always goes through the producer mailbox path: the message is
//! durably accepted as a `ProducerMessageAccepted` event on the recipient
//! session, and the existing producer machinery admits it into the recipient's
//! run at the next safe boundary (`steer`), claims it at the next run start
//! (`queue`), or wakes an idle/finished session through post-send reconcile.
//! User-input steering is intentionally not used for agent mail; using
//! both paths would double-deliver the same message.
//!
//! Both guards are enforced at acceptance: `max_hops` bounds inherited chain
//! depth (computed from the sender's log; mail between a parent and its
//! direct child adds no depth) and `max_inflight_per_pair` bounds
//! one directed sender→recipient window of unacknowledged mail. A limit of `0`
//! disables its guard.

use cookie_agent_protocol::{
    ProducerDeliveryMode, ProducerIdempotencyKey, ProducerMessageId, ProducerOwner, RunId,
    SessionId, SessionOrigin, SessionStatus, ToolCallId,
};

use super::producers::{ProducerAuthority, producer_description};
use crate::runtime::{Engine, EngineError};

/// Stable `send_message:<code>` error codes carried by
/// [`EngineError::Messaging`]. The tool layer shows each with a sentence that
/// says what was wrong and what to do, so a sending model can react (wait,
/// change the call, or give up) and a client can match the code.
pub const MESSAGE_DISABLED: &str = "send_message:disabled";
pub const MESSAGE_INVALID_BODY: &str = "send_message:invalid_body";
pub const MESSAGE_INVALID_ARGUMENTS: &str = "send_message:invalid_arguments";
pub const MESSAGE_UNKNOWN_SESSION: &str = "send_message:unknown_session";
pub const MESSAGE_SELF_SEND: &str = "send_message:self_send";
pub const MESSAGE_INBOX_FULL: &str = "send_message:inbox_full";
pub const MESSAGE_MAX_HOPS_EXCEEDED: &str = "send_message:max_hops_exceeded";
pub const MESSAGE_INFLIGHT_FULL: &str = "send_message:inflight_full";
pub const MESSAGE_ENGINE_SHUTDOWN: &str = "send_message:engine_shutdown";
/// The recipient is held (`docs/site/specs/held-sessions.md`) and the sender
/// is not its parent.
pub const MESSAGE_RECIPIENT_HELD: &str = "send_message:recipient_held";
/// The recipient is an ACP agent's own subagent, which takes no prompts.
pub const MESSAGE_ACP_SUBAGENT: &str = "send_message:acp_subagent";
/// The recipient is an archived root session, which a message does not
/// unarchive.
pub const MESSAGE_RECIPIENT_ARCHIVED: &str = "send_message:recipient_archived";

/// Immutable arguments for one `send_message` tool invocation. The sender
/// triple is engine-derived tool context, never model arguments.
#[derive(Clone, Debug)]
pub struct AgentMessageInvocation {
    pub sender_session_id: SessionId,
    pub sender_run_id: RunId,
    pub sender_tool_call_id: ToolCallId,
    pub recipient_session_id: SessionId,
    pub body: String,
    pub mode: ProducerDeliveryMode,
}

/// Recipient state observed at send time. Delivery mode is never coerced: the
/// requested mode stays effective in every state (safe-boundary admission
/// covers running recipients, claim-at-start covers queued and not-started
/// ones, and the post-send producer reconcile wakes idle or finished ones).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgentRecipientState {
    Running,
    Queued,
    WakingFinished,
    /// A subagent whose delegation has not started its task yet (it waits
    /// for a concurrency slot, or is starting): the message waits for the
    /// run that starts with its brief.
    NotStarted,
}

impl AgentRecipientState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Queued => "queued",
            Self::WakingFinished => "waking_finished",
            Self::NotStarted => "not_started",
        }
    }
}

/// The `send_message` result contract: success means the message is durably
/// accepted (`ProducerMessageAccepted` persisted in the recipient's event
/// log), not that the recipient has consumed it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentMessageHandle {
    pub message_id: ProducerMessageId,
    pub mode: ProducerDeliveryMode,
    pub recipient_state: AgentRecipientState,
}

pub(super) fn messaging_error(code: &'static str, detail: impl Into<String>) -> EngineError {
    EngineError::Messaging {
        code,
        detail: detail.into(),
    }
}

/// The refusal of an empty message.
pub(crate) fn empty_body_error() -> EngineError {
    messaging_error(
        MESSAGE_INVALID_BODY,
        "`content` is empty, so nothing was sent. Put the message in `content`.",
    )
}

/// Maps a shutdown race (`ActorStopped` from actor, registration, or send
/// requests) onto the stable tool-facing code; passes others through.
fn map_shutdown(error: EngineError) -> EngineError {
    match error {
        EngineError::ActorStopped => messaging_error(
            MESSAGE_ENGINE_SHUTDOWN,
            "the daemon is shutting down, so nothing was sent, and no message can be sent \
             until it is back.",
        ),
        other => other,
    }
}

/// Maps a missing session onto the stable `unknown_session` code. Malformed
/// IDs cannot reach this layer; the typed `SessionId` argument rejects them at
/// the tool boundary.
fn map_unknown_session(error: EngineError) -> EngineError {
    match error {
        EngineError::Session(crate::session::SessionError::Missing(session)) => messaging_error(
            MESSAGE_UNKNOWN_SESSION,
            format!(
                "no session has the ID {session}, so nothing was sent. Check the ID; an agent \
                 in your session tree can also be named by its handle, such as \
                 `explore_1a2b3c4d`."
            ),
        ),
        other => other,
    }
}

/// How an agent message tells its recipient to answer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::runtime) enum ReplyHint {
    /// No hint: the recipient cannot send messages.
    None,
    /// Answer with `send_message` to the sender.
    SendMessage,
    /// The sender is the recipient's parent, which gets every turn the
    /// recipient finishes as its report, and the recipient cannot send
    /// messages: the final answer is the reply.
    FinalAnswer,
    /// The sender is the recipient's parent and the recipient can send
    /// messages: `send_message` answers at once, the final answer at the end
    /// of the turn.
    SendMessageOrFinalAnswer,
}

/// Renders the durable agent-mail envelope, materialized as a user turn at
/// the recipient's claim point. The body stays readable to the model; the
/// hint says how to answer the sender.
pub(in crate::runtime) fn render_agent_message_envelope(
    sender_session_id: SessionId,
    sender_short_id: Option<&str>,
    body: &str,
    reply: ReplyHint,
) -> String {
    let sender_label = sender_short_id
        .map(str::to_owned)
        .unwrap_or_else(|| sender_session_id.to_string());
    let reply_hint = match reply {
        ReplyHint::None => String::new(),
        ReplyHint::SendMessage => {
            format!("\n\n[reply with `send_message(to=\"{sender_label}\", content=\"...\")`]")
        }
        ReplyHint::FinalAnswer => format!(
            "\n\n[reply in your final answer: it reaches `{sender_label}` when this turn ends]"
        ),
        ReplyHint::SendMessageOrFinalAnswer => format!(
            "\n\n[reply immediately with `send_message(to=\"{sender_label}\", content=\"...\")`; otherwise reply in your final answer: it always reaches `{sender_label}` when this turn ends]"
        ),
    };
    format!(
        "<agent_message from=\"{}\">\n{body}{reply_hint}\n</agent_message>",
        cookie_agent_protocol::model_text::escape_xml_attribute(&sender_label)
    )
}

/// Relationship label for one send: the recipient's relationship to the
/// sender, derived from stored `SessionOrigin` metadata only: `other_tree`
/// when the two belong to different session trees, else `parent`, `child`,
/// `sibling`, or `*`. This is purely labeling for the ordinary permission
/// pipeline; there is no relationship-based authority check anywhere in the
/// engine.
pub(crate) fn relationship_label(
    sender_origin: &SessionOrigin,
    recipient_origin: &SessionOrigin,
    sender: SessionId,
    recipient: SessionId,
) -> &'static str {
    let parent_of = |origin: &SessionOrigin| match origin {
        SessionOrigin::Delegated {
            parent_session_id, ..
        } => Some(*parent_session_id),
        SessionOrigin::Root => None,
    };
    if origin_root(sender_origin, sender) != origin_root(recipient_origin, recipient) {
        return cookie_agent_engine_permissions::MESSAGE_OTHER_TREE;
    }
    let sender_parent = parent_of(sender_origin);
    let recipient_parent = parent_of(recipient_origin);
    if sender_parent == Some(recipient) {
        "parent"
    } else if recipient_parent == Some(sender) {
        "child"
    } else if sender_parent.is_some() && sender_parent == recipient_parent {
        "sibling"
    } else {
        "*"
    }
}

/// The root of the session tree `session`, whose origin is `origin`, belongs
/// to.
fn origin_root(origin: &SessionOrigin, session: SessionId) -> SessionId {
    match origin {
        SessionOrigin::Root => session,
        SessionOrigin::Delegated {
            root_session_id, ..
        } => *root_session_id,
    }
}

impl Engine {
    /// How a message from `sender` tells `recipient` to answer: its parent's
    /// message is answered by the final answer, which reaches the parent
    /// whatever it says, and by `send_message` when the recipient can send.
    pub(in crate::runtime) fn reply_hint(
        &self,
        sender: SessionId,
        recipient: SessionId,
    ) -> Result<ReplyHint, EngineError> {
        let from_parent = self.parent_of(recipient) == Some(sender);
        Ok(
            match (from_parent, self.send_message_tool_visible(recipient)?) {
                (true, true) => ReplyHint::SendMessageOrFinalAnswer,
                (true, false) => ReplyHint::FinalAnswer,
                (false, true) => ReplyHint::SendMessage,
                (false, false) => ReplyHint::None,
            },
        )
    }

    /// The handle `recipient` is told `sender` by: `None`, for its full
    /// UUID, when the two are in different trees, where a handle does not
    /// resolve.
    pub(in crate::runtime) fn agent_message_sender_label(
        &self,
        sender: SessionId,
        recipient: SessionId,
    ) -> Option<String> {
        let other_tree = matches!(
            (self.session_root(sender), self.session_root(recipient)),
            (Ok(sender_root), Ok(recipient_root)) if sender_root != recipient_root
        );
        if other_tree {
            None
        } else {
            self.session_short_id(sender)
        }
    }

    /// `body` as `recipient` reads a message from `sender`: in its
    /// `<agent_message>` envelope, with the hint on how to answer. A
    /// delegated child's task reads like this too, as its parent's first
    /// message.
    pub(in crate::runtime) fn agent_message_envelope(
        &self,
        sender: SessionId,
        recipient: SessionId,
        body: &str,
    ) -> Result<String, EngineError> {
        Ok(render_agent_message_envelope(
            sender,
            self.agent_message_sender_label(sender, recipient)
                .as_deref(),
            body,
            self.reply_hint(sender, recipient)?,
        ))
    }

    /// Whether the recipient's current governing agent exposes the built-in
    /// `send_message` tool. The provider is checked as well so engine-only
    /// fixtures without the message provider do not receive a misleading
    /// reply hint.
    pub(crate) fn send_message_tool_visible(
        &self,
        session: SessionId,
    ) -> Result<bool, EngineError> {
        let projection = self.messaging_projection(session)?;
        let agent = crate::permissions::governing_agent_for_skills(&projection);
        let visible = crate::permissions::PermissionPipeline::tool_visible_with_overlay(
            &agent,
            Some(&projection.permission_overlay),
            "message",
            None,
        );
        if !visible {
            return Ok(false);
        }
        let providers = self.inner.runtimes.base_providers();
        Ok(providers.iter().any(|provider| {
            provider
                .tools_for_session(&cookie_agent_runtime_api::SessionToolContext::new(session))
                .ok()
                .is_some_and(|tools| tools.iter().any(|tool| tool.name == "send_message"))
        }))
    }

    fn messaging_projection(
        &self,
        session: SessionId,
    ) -> Result<std::sync::Arc<crate::session::SessionProjection>, EngineError> {
        // A session of another tree may load that tree from disk first.
        cookie_agent_engine_store::blocking::off_worker(|| self.inner.store.get(session))
            .map_err(|error| map_unknown_session(error.into()))
    }

    /// The root session of the delegation tree a session belongs to.
    pub(crate) fn session_root(&self, session: SessionId) -> Result<SessionId, EngineError> {
        Ok(origin_root(
            &self.messaging_projection(session)?.meta.origin,
            session,
        ))
    }

    /// Relationship label used as the `message` permission resource for a
    /// sender→recipient pair: `parent`, `child`, `sibling`, `*`, or
    /// `other_tree`.
    ///
    /// # Errors
    ///
    /// Returns [`EngineError::Messaging`] with `send_message:unknown_session`
    /// when either session does not exist.
    pub fn message_relationship(
        &self,
        sender: SessionId,
        recipient: SessionId,
    ) -> Result<&'static str, EngineError> {
        let sender_origin = self.messaging_projection(sender)?.meta.origin.clone();
        // An archived recipient is known from its tree index.
        let recipient_origin = match self.archived_member(recipient) {
            Some(member) => member.summary.meta.origin,
            None => self.messaging_projection(recipient)?.meta.origin.clone(),
        };
        Ok(relationship_label(
            &sender_origin,
            &recipient_origin,
            sender,
            recipient,
        ))
    }

    /// Recipient check: any session the daemon owns takes mail, in the
    /// sender's tree or another (spec Resolved Decision 1, amended
    /// 2026-11-14); whether a send may go is the `message` permission's
    /// call, on the relationship label. Refused here: a send to oneself, an
    /// unknown session, and an ACP agent's own subagent, which takes no
    /// prompts, so mail to it could never be delivered.
    pub(crate) fn ensure_messageable(
        &self,
        sender: SessionId,
        recipient: SessionId,
    ) -> Result<(), EngineError> {
        if sender == recipient {
            return Err(messaging_error(
                MESSAGE_SELF_SEND,
                "`to` names your own session, so nothing was sent. Name another agent; what \
                 is for the user or your parent goes in your final answer.",
            ));
        }
        self.messaging_projection(sender)?;
        // A message to an archived subagent unarchives it
        // (`docs/site/specs/large-sessions.md` section 3.4); an archived
        // root is the user's to bring back.
        if let Some(member) = self.archived_member(recipient) {
            return match member.summary.meta.origin {
                cookie_agent_protocol::SessionOrigin::Delegated { .. } => Ok(()),
                cookie_agent_protocol::SessionOrigin::Root => Err(messaging_error(
                    MESSAGE_RECIPIENT_ARCHIVED,
                    format!(
                        "session {recipient} is archived, and a message unarchives only a \
                         subagent, so nothing was sent. The user can unarchive it from its \
                         Archived page."
                    ),
                )),
            };
        }
        let projection = self.messaging_projection(recipient)?;
        if projection.log.is_acp_subagent() {
            let name = |session: SessionId| self.message_label(session);
            let agent = &projection.creation_agent.agent;
            let parent = self.parent_of(recipient);
            let instead = if parent == Some(sender) {
                " Reach it with your harness's own tools instead.".to_owned()
            } else if let Some(parent) = parent {
                format!(" Message its parent `{}` instead.", name(parent))
            } else {
                String::new()
            };
            let recipient = name(recipient);
            return Err(messaging_error(
                MESSAGE_ACP_SUBAGENT,
                format!(
                    "`{recipient}` is `{agent}`'s own subagent, started by the agent's harness \
                     rather than by cookie, and cookie cannot prompt it, so nothing was \
                     sent.{instead}"
                ),
            ));
        }
        Ok(())
    }

    pub(crate) fn agent_recipient_state(
        &self,
        recipient: SessionId,
    ) -> Result<AgentRecipientState, EngineError> {
        let projection = self.messaging_projection(recipient)?;
        let running = projection.status == SessionStatus::Running
            || self
                .inner
                .sessions
                .active
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .values()
                .any(|active| active.session == recipient);
        if running {
            return Ok(AgentRecipientState::Running);
        }
        if self.delegation_not_started(recipient) {
            return Ok(AgentRecipientState::NotStarted);
        }
        if matches!(
            projection.status,
            SessionStatus::Completed
                | SessionStatus::Failed
                | SessionStatus::Interrupted
                | SessionStatus::Cancelled
        ) {
            return Ok(AgentRecipientState::WakingFinished);
        }
        // An idle recipient: the durable acceptance lands now and is claimed
        // when its next run starts.
        Ok(AgentRecipientState::Queued)
    }

    /// Durably accepts one agent message into the recipient's producer inbox.
    ///
    /// The sender's `ProducerOwner::Agent` registration on the recipient is
    /// found-or-registered per send; registrations are runtime-only by
    /// contract, so re-registration after a process restart is expected and
    /// cheap. The idempotency key derives from `(sender session, run, tool
    /// call)`: a retried call returns the original `message_id` and delivers
    /// once. Registration, the inbox and chain guards, and durable acceptance
    /// run in one command on the recipient's actor.
    ///
    /// Chain depth is computed here, from the *sender's* log, because the hop
    /// basis is the sender run's own durable observation of agent mail — a
    /// different actor's state that the recipient must not reach into. Depth is
    /// monotonic within a run, so two concurrent sends from one run resolve to
    /// the same value, which is the correct answer for both.
    ///
    /// # Errors
    ///
    /// Returns [`EngineError::Messaging`] stable codes for disabled messaging,
    /// invalid bodies, unknown recipients, self sends, full inboxes,
    /// exhausted pair windows, chains past `max_hops`, and shutdown races; [`EngineError::Producer`] for idempotency payload
    /// conflicts.
    pub async fn send_agent_message(
        &self,
        invocation: AgentMessageInvocation,
    ) -> Result<AgentMessageHandle, EngineError> {
        let messaging = &self.inner.config.load().runtime.messaging;
        if !messaging.enabled {
            return Err(messaging_error(
                MESSAGE_DISABLED,
                "agent messages are turned off in this daemon's configuration \
                 (`[messaging] enabled = false`), so nothing was sent, and no message can be \
                 sent. Put what you wanted to say in your final answer.",
            ));
        }
        if invocation.body.trim().is_empty() {
            return Err(empty_body_error());
        }
        if invocation.body.len() > messaging.max_body_bytes {
            let max = messaging.max_body_bytes;
            return Err(messaging_error(
                MESSAGE_INVALID_BODY,
                if max == 0 {
                    "this daemon's configuration takes no message body \
                     (`[messaging] max_body_bytes = 0`), so nothing was sent, and no message \
                     can be sent. Put what you wanted to say in your final answer."
                        .to_owned()
                } else {
                    format!(
                        "the message is {} bytes, over the {max}-byte limit \
                         (`[messaging] max_body_bytes`), so nothing was sent. Shorten it, or \
                         write the long part to a file and send its path.",
                        invocation.body.len()
                    )
                },
            ));
        }
        self.ensure_messageable(
            invocation.sender_session_id,
            invocation.recipient_session_id,
        )?;
        let recipient_state = self.agent_recipient_state(invocation.recipient_session_id)?;
        let reply = self.reply_hint(
            invocation.sender_session_id,
            invocation.recipient_session_id,
        )?;
        let sender = self.messaging_projection(invocation.sender_session_id)?;
        let sender_agent_type = sender.creation_agent.agent.to_string();
        let mut hop = self
            .goal_producer_projection(invocation.sender_session_id)?
            .inherited_agent_hop(invocation.sender_run_id);
        // Mail between a parent and its direct child is not a hop: it carries
        // the depth the sender inherited unchanged, so the pair can exchange
        // as much as they need and `max_hops` never refuses it.
        if self.parent_and_child(
            invocation.sender_session_id,
            invocation.recipient_session_id,
        ) {
            hop = hop.saturating_sub(1);
        }
        let authority = ProducerAuthority {
            owner: ProducerOwner::Agent {
                session_id: invocation.sender_session_id,
            },
            connection_epoch: None,
        };
        let key = ProducerIdempotencyKey::new(format!(
            "agent-message:{}:{}:{}",
            invocation.sender_session_id, invocation.sender_run_id, invocation.sender_tool_call_id
        ))
        .expect("agent message idempotency key fits the producer key bound");
        // Where it came from, as the recipient's transcript labels it.
        let source = match self.message_relationship(
            invocation.sender_session_id,
            invocation.recipient_session_id,
        )? {
            "child" => cookie_agent_protocol::MessageSource::Parent,
            "sibling" => cookie_agent_protocol::MessageSource::Sibling,
            "parent" => cookie_agent_protocol::MessageSource::Child,
            "*" => cookie_agent_protocol::MessageSource::Tree,
            _ => cookie_agent_protocol::MessageSource::OtherTree,
        };
        let description = producer_description(
            cookie_agent_protocol::AGENT_MESSAGE_DESCRIPTION_PREFIX,
            &cookie_agent_protocol::message_source(
                source,
                sender.meta.short_id.as_deref(),
                invocation.sender_session_id,
            ),
        );
        let recipient = invocation.recipient_session_id;
        let mode = invocation.mode;
        let message_id = self
            .on_actor(recipient, move |engine| {
                let producer_id =
                    engine.find_or_register_agent_producer_direct(recipient, &authority)?;
                engine.accept_agent_message_direct(
                    recipient,
                    &authority,
                    producer_id,
                    mode,
                    key,
                    description,
                    invocation.sender_session_id,
                    &sender_agent_type,
                    invocation.body,
                    reply,
                    hop,
                )
            })
            .await
            .map_err(map_shutdown)?;
        Ok(AgentMessageHandle {
            message_id,
            mode: invocation.mode,
            recipient_state,
        })
    }

    /// How a refusal names `session`: its handle, or its ID.
    pub(super) fn message_label(&self, session: SessionId) -> String {
        self.messaging_projection(session)
            .ok()
            .and_then(|projection| projection.meta.short_id.clone())
            .unwrap_or_else(|| session.to_string())
    }

    /// Whether one of the two sessions is the other's direct parent.
    fn parent_and_child(&self, a: SessionId, b: SessionId) -> bool {
        self.parent_of(a) == Some(b) || self.parent_of(b) == Some(a)
    }

    /// The session `session` was delegated from, if any.
    fn parent_of(&self, session: SessionId) -> Option<SessionId> {
        match self.inner.store.get(session).ok()?.meta.origin {
            SessionOrigin::Delegated {
                parent_session_id, ..
            } => Some(parent_session_id),
            SessionOrigin::Root => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ReplyHint, render_agent_message_envelope};
    use cookie_agent_protocol::SessionId;

    #[test]
    fn agent_message_envelope_keeps_body_readable_and_reply_hint_optional() {
        let sender = SessionId::new_v7();
        let with_hint = render_agent_message_envelope(
            sender,
            Some("explore_1a2b3c4d"),
            "Message written by the sending agent",
            ReplyHint::SendMessage,
        );
        assert!(
            with_hint.starts_with(
                "<agent_message from=\"explore_1a2b3c4d\">\nMessage written by the sending agent\n\n["
            ),
            "{with_hint}"
        );
        // Every form of the hint shows the call in full, `content` included,
        // for a model that has not loaded the tool's schema.
        for reply in [ReplyHint::SendMessage, ReplyHint::SendMessageOrFinalAnswer] {
            let hint = render_agent_message_envelope(sender, Some("explore_1a2b3c4d"), "x", reply);
            assert!(
                hint.contains("`send_message(to=\"explore_1a2b3c4d\", content=\"...\")`"),
                "{hint}"
            );
        }

        let without_hint = render_agent_message_envelope(
            sender,
            Some("explore_1a2b3c4d"),
            "Message written by the sending agent",
            ReplyHint::None,
        );
        assert_eq!(
            without_hint,
            "<agent_message from=\"explore_1a2b3c4d\">\nMessage written by the sending agent\n</agent_message>"
        );

        // From a parent: the child's final answer is the reply.
        let from_parent = render_agent_message_envelope(
            sender,
            Some("main"),
            "Also check the tests",
            ReplyHint::FinalAnswer,
        );
        assert_eq!(
            from_parent,
            "<agent_message from=\"main\">\nAlso check the tests\n\n[reply in your final answer: it reaches `main` when this turn ends]\n</agent_message>"
        );
    }
}
