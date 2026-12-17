//! `SessionMeta::queue`: what came in for a session and was not sent to its
//! model yet (`docs/site/specs/restart-recovery.md` section 5).

use cookie_agent_protocol::{
    EventPayload, InputDelivery, Open, ProducerDeliveryMode, ProducerOwner, QueueItem,
    QueueItemKind, SessionStatus, StoredEvent, UserContent, UserContentPart, queue_item_title,
};
use jiff::Timestamp;

use super::SessionProjection;
use crate::goal_projection::{ProducerMessageRecord, pending};

/// `projection`'s waiting inputs, in the order its model gets them:
///
/// 1. the restart notice, which goes first in the run that takes it;
/// 2. while a run goes, what it takes at its next step: the user's steered
///    messages and the producers' steered messages, by seq; when none goes,
///    every producer's message and the user's messages admitted outside a
///    run, by seq;
/// 3. while a run goes, the producers' messages that wait for its end;
/// 4. the user's queued messages, with the steered ones a restart carried
///    over, by seq.
///
/// `delayed_until` is when the run that takes them starts, while a retry's
/// backoff delays it; it is reported only when no run goes.
#[must_use]
pub fn queue_items(
    projection: &SessionProjection,
    delayed_until: Option<Timestamp>,
) -> Vec<QueueItem> {
    let state = projection.log.state();
    let running = projection
        .runs
        .values()
        .find(|run| run.status == SessionStatus::Running)
        .map(|run| run.id);
    let mut keyed: Vec<((u8, u64), QueueItem)> = Vec::new();
    if let Some(run) = running {
        for event in state.pending_inputs(run) {
            if let Some(item) = user_item(event, InputDelivery::Steer, true) {
                keyed.push(((1, event.seq), item));
            }
        }
    } else {
        for event in state.runless_pending_inputs() {
            if let Some(item) = user_item(event, InputDelivery::Steer, false) {
                keyed.push(((1, event.seq), item));
            }
        }
    }
    for event in state.carried_inputs() {
        if let Some(item) = user_item(event, InputDelivery::Queue, false) {
            keyed.push(((3, event.seq), item));
        }
    }
    for queued in state.queue().entries() {
        keyed.push((
            (3, queued.queued_seq),
            QueueItem {
                kind: QueueItemKind::User,
                mode: InputDelivery::Queue,
                title: queue_item_title(&content_text(&queued.content)),
                seq: Some(queued.queued_seq),
                origin: queued.origin.clone(),
                message: None,
                producer_owner: None,
                take_back: true,
                dismiss: false,
                delayed_until: None,
            },
        ));
    }
    let producers = state.producers();
    for message in producers.messages.iter().filter(|message| waiting(message)) {
        let kind = producer_kind(&message.producer_owner);
        let group = match (kind, running, message.mode) {
            (QueueItemKind::RestartNotice, ..) => 0,
            (_, Some(_), ProducerDeliveryMode::Queue) => 2,
            _ => 1,
        };
        let title = if message.description.as_str().trim().is_empty() {
            queue_item_title(&content_text(&message.body))
        } else {
            queue_item_title(message.description.as_str())
        };
        keyed.push((
            (group, message.accepted_seq),
            QueueItem {
                kind,
                mode: match message.mode {
                    ProducerDeliveryMode::Steer => InputDelivery::Steer,
                    ProducerDeliveryMode::Queue => InputDelivery::Queue,
                },
                title,
                seq: None,
                origin: None,
                message: Some(message.message_id),
                producer_owner: Some(message.producer_owner.clone()),
                take_back: false,
                dismiss: kind == QueueItemKind::RestartNotice,
                delayed_until: None,
            },
        ));
    }
    keyed.sort_by_key(|(key, _)| *key);
    let delayed_until = delayed_until.filter(|_| running.is_none());
    keyed
        .into_iter()
        .map(|(_, mut item)| {
            item.delayed_until = delayed_until;
            item
        })
        .collect()
}

/// Whether `message` still waits for a run to take it: neither consumed nor
/// dismissed, and no run admitted or claimed it.
fn waiting(message: &ProducerMessageRecord) -> bool {
    pending(message) && message.admission.is_none() && message.claims.is_empty()
}

/// The user's `user_input_admitted` `event` as a queue item.
fn user_item(event: &StoredEvent, mode: InputDelivery, take_back: bool) -> Option<QueueItem> {
    let EventPayload::UserInputAdmitted { content, .. } = &event.payload else {
        return None;
    };
    Some(QueueItem {
        kind: QueueItemKind::User,
        mode,
        title: queue_item_title(&content_text(content)),
        seq: Some(event.seq),
        origin: event.origin.clone(),
        message: None,
        producer_owner: None,
        take_back,
        dismiss: false,
        delayed_until: None,
    })
}

/// What a message of `owner` is.
#[must_use]
pub fn producer_kind(owner: &ProducerOwner) -> QueueItemKind {
    if owner.subagent_report_child().is_some() {
        return QueueItemKind::SubagentReport;
    }
    match owner {
        ProducerOwner::External { source, .. } => {
            if source.cron_job().is_some() {
                QueueItemKind::Cron
            } else if source.webhook_id().is_some() {
                QueueItemKind::Webhook
            } else if source.as_str().starts_with("runtime:") {
                QueueItemKind::Runtime
            } else {
                QueueItemKind::Plugin
            }
        }
        ProducerOwner::Delegation { .. } | ProducerOwner::Subagent { .. } => {
            QueueItemKind::SubagentReport
        }
        ProducerOwner::Goal { .. } | ProducerOwner::GoalControl { .. } => QueueItemKind::Goal,
        ProducerOwner::Agent { .. } => QueueItemKind::AgentMail,
        ProducerOwner::Tool { .. } => QueueItemKind::BackgroundResult,
        ProducerOwner::AcpAgent { .. } => QueueItemKind::AcpAgent,
        ProducerOwner::Restart {} => QueueItemKind::RestartNotice,
        ProducerOwner::Unknown => QueueItemKind::Unknown,
    }
}

/// `content`'s text, with a placeholder for each file.
fn content_text(content: &UserContent) -> String {
    content
        .parts()
        .iter()
        .map(|part| match part {
            Open::Known(UserContentPart::Text { text }) => text.clone(),
            Open::Known(UserContentPart::File { .. }) => "[file]".to_owned(),
            Open::Unknown { tag, .. } => format!("[{tag}]"),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use cookie_agent_protocol::{AgentId, SessionId};

    #[test]
    fn a_subagents_report_is_filed_as_one_whichever_agent_it_reports_to() {
        let child = SessionId::new_v7();
        let acp = |sender| ProducerOwner::AcpAgent {
            agent: AgentId::new("claude").expect("agent"),
            sender,
        };
        assert_eq!(
            producer_kind(&ProducerOwner::Subagent { session_id: child }),
            QueueItemKind::SubagentReport
        );
        assert_eq!(
            producer_kind(&acp(Some(child))),
            QueueItemKind::SubagentReport
        );
        // The agent's own work, or a message nobody can name, is not one.
        assert_eq!(producer_kind(&acp(None)), QueueItemKind::AcpAgent);
    }
}
