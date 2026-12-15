//! Whether this connection owns a session it opens. The daemon answers
//! `session.resume` for a session another cookie process holds with
//! `session_owned_elsewhere`; such a session is shown as a read-only
//! snapshot, which no live tail keeps current.

use cookie_agent_protocol::{SessionId, SessionMeta, SessionResumeParams, SessionResumeResult};
use cookie_agent_protocol_transport::{Client, ClientError};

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
