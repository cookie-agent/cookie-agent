//! The last thing an agent said in a run.

use cookie_agent_protocol::{
    EventPayload, Open, PersistedAssistantPart, RunOutcome, SessionId, StoredEvent,
};

use super::{EVENTS_FILE, SessionError, SessionStore, child_recovery};
use crate::events::{EventLog, EventLogError};

/// Folds one run's events into its completed answer, else its last model
/// turn's text.
#[derive(Default)]
pub struct RunText {
    answer: Option<String>,
    turn: Option<String>,
}

impl RunText {
    /// Folds the run's next event. A new run starts afresh.
    pub fn observe(&mut self, payload: &EventPayload) {
        match payload {
            EventPayload::RunStarted { .. } => *self = Self::default(),
            EventPayload::ModelTurnCommitted { turn, .. } => {
                let text = turn
                    .content
                    .iter()
                    .filter_map(|part| match part {
                        PersistedAssistantPart::Text { text, .. } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<String>();
                if !text.is_empty() {
                    self.turn = Some(text);
                }
            }
            EventPayload::RunFinished {
                outcome:
                    Open::Known(RunOutcome::Completed {
                        final_text: Some(text),
                        ..
                    }),
            } => self.answer = Some(text.clone()),
            _ => {}
        }
    }

    #[must_use]
    pub fn finish(self) -> String {
        self.answer.or(self.turn).unwrap_or_default()
    }
}

/// What the latest run of `log` said last; empty when it said nothing.
pub(super) fn last_text(log: &EventLog) -> Result<String, EventLogError> {
    let mut text = RunText::default();
    for event in log.history_for_run(None) {
        let event: std::sync::Arc<StoredEvent> = event?;
        text.observe(&event.payload);
    }
    Ok(text.finish())
}

impl SessionStore {
    /// What `id`'s latest run said last; empty when it said nothing. A finished
    /// subagent's saved summary answers without its log.
    pub fn last_text(&self, id: SessionId) -> Result<String, SessionError> {
        if !self.is_resident(id) && self.is_filed_child(id) {
            let log = self.resolve_dir(id)?.join(EVENTS_FILE);
            if let Some(text) = child_recovery::stamp(&log)
                .and_then(|stamp| child_recovery::load(&log, id, &stamp))
                .and_then(|child| child.last_text)
            {
                return Ok(text);
            }
        }
        Ok(last_text(&*self.readable_log(id)?)?)
    }
}
