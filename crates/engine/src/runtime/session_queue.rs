//! The queue box's reads (`docs/site/specs/restart-recovery.md` section 5):
//! `SessionMeta::queue` lists what waits for a session's model, each item by
//! its title; this reads one waiting message whole.

use cookie_agent_protocol::{ProducerMessageId, SessionId, SessionQueueReadResult};

use super::{Engine, EngineError};

impl Engine {
    /// `session.queue.read`: the whole of `message`, while it waits in
    /// `session`'s queue.
    ///
    /// # Errors
    ///
    /// When the session is unknown or its log cannot be read.
    pub async fn read_queue_item(
        &self,
        session: SessionId,
        message: ProducerMessageId,
    ) -> Result<SessionQueueReadResult, EngineError> {
        let engine = self.clone();
        super::on_blocking_pool(move || {
            let projection = engine.inner.store.get(session)?;
            let Some(item) = crate::session::queue::queue_items(&projection, None)
                .into_iter()
                .find(|item| item.message == Some(message))
            else {
                return Ok(SessionQueueReadResult::Gone);
            };
            let producers = projection.log.state().producers();
            let Some(record) = producers
                .messages
                .iter()
                .find(|record| record.message_id == message)
            else {
                return Ok(SessionQueueReadResult::Gone);
            };
            Ok(SessionQueueReadResult::Read {
                title: item.title,
                content: record.body.clone(),
            })
        })
        .await
    }
}
