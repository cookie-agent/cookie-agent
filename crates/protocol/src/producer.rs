use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    AgentId, GoalId, InvocationId, ProducerId, ProducerIdempotencyKey, ProducerName,
    ProducerSource, SessionId, ToolCallId,
};

/// What the description of a message another agent sent a session starts
/// with: an `agent` producer message's, and an `acp_agent` one's whose body
/// is the task the ACP agent's subagent got from its parent. Where it came
/// from follows: `parent agent <short_id>`, `subagent <short_id>`,
/// `sibling agent <short_id>`, `agent <short_id>` for another session of
/// the tree, or `another session <uuid>`. Clients show the parent's as a
/// message bubble labelled `from …`, any other as a block of its own.
pub const AGENT_MESSAGE_DESCRIPTION_PREFIX: &str = "Message from ";

/// The description an `agent` producer message had before
/// [`AGENT_MESSAGE_DESCRIPTION_PREFIX`], the sender's agent type following.
pub const LEGACY_AGENT_MESSAGE_DESCRIPTION_PREFIX: &str = "Agent message from ";

/// The description an `acp_agent` producer message holding a subagent's
/// task had before [`AGENT_MESSAGE_DESCRIPTION_PREFIX`].
pub const LEGACY_ACP_TASK_DESCRIPTION: &str = "Started with a task";

/// The origin of the events the engine writes for a delegation, the
/// delegated child's first input among them. When that input is a task an
/// agent gave, its text is an `<agent_message>` from the parent, as every
/// later message from it is; clients show it as the parent's message.
pub const DELEGATION_ORIGIN: &str = "engine:delegation";

/// Where a message to a session came from, relative to that session, as
/// its description names it after [`AGENT_MESSAGE_DESCRIPTION_PREFIX`].
#[must_use]
pub fn message_source(
    relationship: MessageSource,
    short_id: Option<&str>,
    session: SessionId,
) -> String {
    let name = short_id.map_or_else(|| session.to_string(), str::to_owned);
    match relationship {
        MessageSource::Parent => format!("parent agent {name}"),
        MessageSource::Child => format!("subagent {name}"),
        MessageSource::Sibling => format!("sibling agent {name}"),
        MessageSource::Tree => format!("agent {name}"),
        MessageSource::OtherTree => format!("another session {session}"),
    }
}

/// How the sender of a message stands to the session it went to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MessageSource {
    /// The session's parent.
    Parent,
    /// One of the session's children.
    Child,
    /// Another child of the session's parent.
    Sibling,
    /// Another session of the session's tree, neither its parent, a child,
    /// nor a sibling.
    Tree,
    /// A session of another tree.
    OtherTree,
}

/// Stable identity used with session + idempotency key for durable deduplication.
/// External identifies a producer outside the daemon, a plugin or a runtime:
/// the engine derives `source` from the authenticated connection, never from
/// send parameters, and the sender chooses `name` when it registers. The
/// connection epoch that authorizes live sends is runtime-only and never part
/// of this durable owner or the deduplication key.
/// GoalControl identifies engine-authored lifecycle steering, not a continuation
/// reminder; its accepted messages survive goal-controller teardown.
/// Agent identifies an in-tree agent mail sender; the session identity is
/// engine-derived from the executing tool context, never from model arguments.
/// Tool identifies the background result of one tool call that ran in the
/// background; the call identity is engine-derived from the executing tool
/// context, never from model arguments.
/// Subagent identifies a delegated session reporting its finished turns to
/// its parent.
/// AcpAgent identifies the session's ACP agent starting work on its own
/// (`docs/site/specs/acp-v2.md` section 6); the engine derives it from the
/// live ACP session, and its messages are never sent to the agent.
/// The owner is durable and participates in `(session, owner, key)` dedup.
/// It is open (client and plugin protocol 3.0.0): a kind this build does not
/// know reads as [`ProducerOwner::Unknown`], so a new kind is a minor change.
#[derive(Clone, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[schemars(extend("x-open" = true))]
pub enum ProducerOwner {
    /// A plugin's or a runtime's named producer.
    External {
        source: ProducerSource,
        name: ProducerName,
    },
    Delegation {
        invocation_id: InvocationId,
    },
    Goal {
        goal_id: GoalId,
    },
    GoalControl {
        goal_id: GoalId,
    },
    Agent {
        session_id: SessionId,
    },
    Tool {
        tool_call_id: ToolCallId,
    },
    /// A delegated session reporting a finished turn to its parent.
    Subagent {
        session_id: SessionId,
    },
    /// The session's ACP agent, starting work no prompt of cookie's started.
    /// `sender` is the agent's own subagent session whose message started
    /// it (client protocol 4.10.0), when it was one: clients link the
    /// message's label to it. Absent for a message from the parent, from
    /// any other session, and for work that no message started.
    AcpAgent {
        agent: AgentId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sender: Option<SessionId>,
    },
    /// The engine's restart notice: a daemon restart cut the session's run
    /// off (`docs/site/specs/restart-recovery.md` section 4, client protocol
    /// 3.0.0). Its idempotency key names the run, so one run gets one
    /// notice; it goes first in the run that takes it, and the user may
    /// dismiss it (`session.queue.dismiss`).
    Restart {},
    /// A kind of owner from a newer peer, which this build does not know.
    /// Readers tolerate it, and the engine never writes it.
    #[serde(other)]
    #[schemars(skip)]
    Unknown,
}

impl ProducerOwner {
    /// The subagent session a message of this owner is the report of: a
    /// native subagent's, or the one of an ACP agent's own subagents that
    /// sent its idle session a message. Every client and the engine handle
    /// both as a subagent's report.
    #[must_use]
    pub fn subagent_report_child(&self) -> Option<SessionId> {
        match self {
            Self::Subagent { session_id } => Some(*session_id),
            Self::AcpAgent {
                sender: Some(child),
                ..
            } => Some(*child),
            _ => None,
        }
    }

    /// The external owner `name` of `source`.
    #[must_use]
    pub fn external(source: ProducerSource, name: ProducerName) -> Self {
        Self::External { source, name }
    }

    /// The source of an external owner.
    #[must_use]
    pub fn source(&self) -> Option<&ProducerSource> {
        match self {
            Self::External { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Per-send mode. Queue remains accepted-but-deferred during an active run;
/// steer joins the next safe request without interrupting an in-flight request.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProducerDeliveryMode {
    Steer,
    Queue,
}

/// Read-only runtime record. Never persist or restore a registration ID.
/// A fresh registration is required on each process start, even for retries.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct ProducerRegistration {
    pub producer_id: ProducerId,
    pub producer_owner: ProducerOwner,
    pub session_id: SessionId,
    pub age_ms: u64,
}

crate::open_enum! {
    /// The recovery state of a producer source: whether it has restored the
    /// external work it tracks since it connected.
    #[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ProducerSourceStatus {
        Starting,
        Ready,
        Failed,
        Disabled,
    }
}

/// Runtime startup readiness of a producer source (a producer-capable plugin
/// or runtime), not a durable producer record or recovery blob.
/// Failed/disabled means external work is unknown, not that work is complete.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct ProducerSourceState {
    pub source: ProducerSource,
    pub status: ProducerSourceStatus,
}

// --- producer operations, shared by the plugin and runtime protocols ----------

/// Sender-to-engine request; the connection supplies the producer's source,
/// and `name` labels this producer among the source's others. Registration is
/// allowed during recovery and does not wait for goal readiness.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProducerRegisterParams {
    pub session_id: SessionId,
    pub name: crate::ProducerName,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct ProducerRegisterResult {
    pub producer_id: ProducerId,
}

/// Send requires a live registration owned by this connection and session.
/// Identical (session, stable owner, key) retries return the original receipt;
/// different description, body, or mode is rejected. A missing ACK is commit-uncertain.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProducerSendParams {
    pub session_id: SessionId,
    pub producer_id: ProducerId,
    pub mode: crate::ProducerDeliveryMode,
    pub idempotency_key: ProducerIdempotencyKey,
    #[serde(deserialize_with = "deserialize_producer_description")]
    pub description: crate::SafeDisplayText,
    pub body: String,
}

fn deserialize_producer_description<'de, D>(
    deserializer: D,
) -> Result<crate::SafeDisplayText, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let description = crate::SafeDisplayText::deserialize(deserializer)?;
    if description.as_str().trim().is_empty() {
        return Err(serde::de::Error::custom("description must not be blank"));
    }
    Ok(description)
}

/// Returned only after durable ProducerMessageAccepted append. Retries return
/// this same receipt, including after consumption, with no second acceptance.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct ProducerSendResult {
    pub message_id: crate::ProducerMessageId,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProducerUnregisterParams {
    pub session_id: SessionId,
    pub producer_id: ProducerId,
}

/// Unregister does not remove accepted messages; zero-send unregister is valid.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct ProducerUnregisterResult {}

/// Discard an owned message only while it remains waiting. Authority is the live
/// connection's source and the session, not a registration: any message of the
/// source, whatever its producer name.
///
/// A durable actor claim reserves the message and removes it from waiting before
/// request preparation and hooks. Discard rejects until that claim is released,
/// even before network activity; a claim does not prove provider receipt or execution.
/// Release after failed preparation or cancellation may return an unconsumed
/// message to waiting. Consumed messages cannot return or be discarded.
/// Discard rejection makes no exactly-once claim about execution or external effects.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProducerDiscardParams {
    pub session_id: SessionId,
    pub message_id: crate::ProducerMessageId,
}

/// Already-discarded owned messages succeed; consumed or currently claimed messages reject.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct ProducerDiscardResult {}

/// `producer/recovery/start`: the daemon to a producer source (a plugin or a
/// runtime), never a deadlineful pending request. Restore from the source's
/// own storage or services and report completion on the same connection. No
/// response, recovery deadline, replay, or eager session adoption is implied.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct RecoveryStartParams {}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum RecoveryOutcome {
    Ready,
    Failed { message: crate::SafeErrorMessage },
}

/// `producer/recovery/complete`: a producer source's recovery outcome. The
/// daemon owns the starting and disabled states; the connection supplies the
/// source and its epoch out of band.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryCompleteParams {
    pub outcome: RecoveryOutcome,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct RecoveryCompleteResult {}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn external_owners_round_trip_with_their_source_and_name() {
        let owner = ProducerOwner::external(
            ProducerSource::runtime("local").unwrap(),
            ProducerName::new("ci-watcher").unwrap(),
        );
        let wire = serde_json::to_value(&owner).unwrap();
        assert_eq!(
            wire,
            json!({"type": "external", "source": "runtime:local", "name": "ci-watcher"})
        );
        assert_eq!(
            serde_json::from_value::<ProducerOwner>(wire).unwrap(),
            owner
        );
    }

    /// The owner is open: a kind this build does not know, such as a newer
    /// peer's (or the `plugin` owner from before external owners), reads as
    /// `Unknown`; a known kind with a malformed body is still an error.
    #[test]
    fn an_unknown_owner_kind_reads_as_unknown() {
        for unknown in [
            json!({"type": "plugin", "plugin": "jobs"}),
            json!({"type": "from_a_newer_peer"}),
        ] {
            assert_eq!(
                serde_json::from_value::<ProducerOwner>(unknown).unwrap(),
                ProducerOwner::Unknown
            );
        }
        for malformed in [
            json!({"type": "agent", "session_id": "not-a-uuid"}),
            json!({"type": "external", "source": "runtime:local"}),
        ] {
            assert!(serde_json::from_value::<ProducerOwner>(malformed).is_err());
        }
        assert_eq!(
            serde_json::from_value::<ProducerOwner>(json!({"type": "restart"})).unwrap(),
            ProducerOwner::Restart {}
        );
    }

    #[test]
    fn producer_names_and_sources_are_bounded_labels() {
        for valid in ["default", "ci-watcher", "a", "0.watch_1", &"a".repeat(64)] {
            assert!(ProducerName::new(valid).is_ok(), "{valid}");
        }
        for invalid in ["", "CI", "-ci", ".ci", "ci watcher", &"a".repeat(65)] {
            assert!(ProducerName::new(invalid).is_err(), "{invalid}");
        }
        assert_eq!(
            ProducerSource::plugin("jobs").unwrap().plugin_name(),
            Some("jobs")
        );
        assert_eq!(
            ProducerSource::runtime("local").unwrap().runtime_id(),
            Some("local")
        );
        for invalid in [
            "plugin",
            "plugin:",
            "plugin: ",
            ":jobs",
            "Plugin:jobs",
            "plugin:a\nb",
        ] {
            assert!(ProducerSource::new(invalid).is_err(), "{invalid}");
        }
    }
}
