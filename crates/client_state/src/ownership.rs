//! Whether this connection owns a session it opens. The daemon answers
//! `session.resume` for a session another cookie process holds with
//! `session_owned_elsewhere`; such a session is shown as a read-only
//! snapshot, which no live tail keeps current.

use cookie_agent_protocol::{
    SessionId, SessionMeta, SessionOrigin, SessionResumeParams, SessionResumeResult, SessionStatus,
    SessionSubmitInputResult,
};
use cookie_agent_protocol_transport::{Client, ClientError};

use crate::send::Unsent;

/// What resuming a session said about who owns it.
pub enum SessionOwnershipOutcome {
    /// This connection's daemon owns it now.
    Owned(Box<SessionMeta>),
    /// Another cookie process owns it: a read-only snapshot.
    Foreign,
    /// Resuming failed for another reason; the session stays read-only.
    Failed(String),
}

impl SessionOwnershipOutcome {
    /// Classifies a `session.resume` result.
    pub fn of_resume(result: Result<SessionResumeResult, ClientError>) -> Self {
        match result {
            Ok(result) => Self::Owned(Box::new(result.session)),
            Err(error) if session_owned_by_another_process(&error) => Self::Foreign,
            // The detail names the cause (an unreadable lock, a full
            // disk); the message alone says only that the daemon failed.
            Err(error) => Self::Failed(error.detail().unwrap_or_else(|| error.to_string())),
        }
    }
}

/// Why a session takes no input in a client. A session whose resume is
/// still unanswered has no reason: input sent meanwhile is safe, as the
/// daemon takes the session for it or refuses it and the client puts the
/// message back in the draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadOnly {
    /// Another cookie process owns it: a read-only snapshot.
    Foreign,
    /// Resuming it failed, with the daemon's error; the client offers a
    /// retry.
    Failed(String),
}

impl ReadOnly {
    /// What a client says when the user tries to send to such a session.
    #[must_use]
    pub fn input_refused(&self) -> &'static str {
        match self {
            Self::Foreign => "This session is owned by another cookie process; input is disabled.",
            Self::Failed(_) => "This session could not be resumed; retry it to send.",
        }
    }
}

impl SessionOwnershipOutcome {
    /// What a client marks the session as once this answer arrives: no
    /// reason when it is owned here now.
    #[must_use]
    pub fn read_only(&self) -> Option<ReadOnly> {
        match self {
            Self::Owned(_) => None,
            Self::Foreign => Some(ReadOnly::Foreign),
            Self::Failed(error) => Some(ReadOnly::Failed(error.clone())),
        }
    }
}

/// Whether a client opening `session` resumes it to learn who owns it. A
/// subagent with nothing running is only shown: `event.subscribe` reads
/// it, and the first input sent to it says who owns it
/// ([`owned_after_send`]). Resuming adopts a session, and a tree's
/// adoptions wait on each other, so opening many of a tree's subagents at
/// once queued each for seconds. A session the client knows nothing of is
/// resumed.
#[must_use]
pub fn resumes_on_open(session: Option<&SessionMeta>) -> bool {
    session.is_none_or(|meta| {
        !matches!(meta.origin, SessionOrigin::Delegated { .. })
            || meta.status == SessionStatus::Idle
            || crate::activity::session_has_live_work(meta)
    })
}

/// What the daemon's answer to input sent to a session says of who owns
/// it: the daemon takes a session for the input it is sent, so one that
/// took the input is owned here now, and one another cookie process owns
/// refuses it. `None` when the answer says neither.
#[must_use]
pub fn owned_after_send(result: &Result<SessionSubmitInputResult, Unsent>) -> Option<bool> {
    match result {
        Ok(_) => Some(true),
        Err(Unsent::Failed(error)) if session_owned_by_another_process(error) => Some(false),
        Err(_) => None,
    }
}

/// Resumes `session_id` and classifies who owns it.
pub async fn classify_session(client: &Client, session_id: SessionId) -> SessionOwnershipOutcome {
    SessionOwnershipOutcome::of_resume(
        client
            .resume_session(SessionResumeParams {
                session: session_id,
            })
            .await,
    )
}

/// Whether the daemon refused because another cookie process owns the
/// session.
pub fn session_owned_by_another_process(error: &ClientError) -> bool {
    error.is(&cookie_agent_protocol::errors::SESSION_OWNED_ELSEWHERE)
}

#[cfg(test)]
mod tests {
    use cookie_agent_protocol::{
        InvocationId, RunId, SessionOrigin, SessionStatus, ToolCallId, WaitingOn,
    };

    use super::{owned_after_send, resumes_on_open};
    use crate::activity::tests::meta;
    use crate::send::Unsent;

    #[test]
    fn only_a_subagent_with_nothing_running_opens_without_a_resume() {
        assert!(resumes_on_open(None));
        let root = meta(SessionStatus::Completed, &[]);
        assert!(resumes_on_open(Some(&root)));
        let mut subagent = meta(SessionStatus::Completed, &[]);
        subagent.origin = SessionOrigin::Delegated {
            root_session_id: root.session_id,
            parent_session_id: root.session_id,
            parent_run_id: RunId::new_v7(),
            parent_tool_call_id: ToolCallId::new_v7(),
            invocation_id: InvocationId::new_v7(),
            depth: 1,
        };
        for status in [
            SessionStatus::Completed,
            SessionStatus::Failed,
            SessionStatus::Cancelled,
            SessionStatus::Interrupted,
        ] {
            subagent.status = status;
            assert!(!resumes_on_open(Some(&subagent)), "{status:?}");
        }
        for status in [SessionStatus::Idle, SessionStatus::Running] {
            subagent.status = status;
            assert!(resumes_on_open(Some(&subagent)), "{status:?}");
        }
        subagent.status = SessionStatus::Completed;
        subagent.waiting_on = vec![WaitingOn::BackgroundCall];
        assert!(resumes_on_open(Some(&subagent)));
    }

    #[test]
    fn input_the_daemon_took_says_it_owns_the_session() {
        let started = cookie_agent_protocol::SessionSubmitInputResult::Started {
            run_id: RunId::new_v7(),
        };
        assert_eq!(owned_after_send(&Ok(started)), Some(true));
        let elsewhere = cookie_agent_protocol_transport::ClientError::Rpc(
            cookie_agent_protocol::JsonRpcError {
                code: -32000,
                message: "owned elsewhere".into(),
                data: Some(serde_json::json!({"code": "session_owned_elsewhere"})),
            },
        );
        assert_eq!(
            owned_after_send(&Err(Unsent::Failed(elsewhere))),
            Some(false)
        );
        assert_eq!(owned_after_send(&Err(Unsent::NotConnected)), None);
    }
}
