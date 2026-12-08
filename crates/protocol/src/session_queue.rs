//! What waits for a session's model: `SessionMeta::queue`
//! (`docs/site/specs/restart-recovery.md` section 5, client protocol 3.1.0).

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{EventOrigin, InputDelivery, ProducerMessageId, ProducerOwner};

crate::open_enum! {
    /// What a waiting input is, for the row a client draws: its icon and
    /// what a click on it does. A value this build does not know reads as
    /// `Unknown`, still an input that waits.
    #[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub enum QueueItemKind {
        /// The user's message: steered into the running run (`mode` steer)
        /// or queued behind it (`mode` queue).
        User,
        /// The engine's restart notice (`ProducerOwner::Restart`).
        RestartNotice,
        /// A subagent's report, or a background delegation's result.
        SubagentReport,
        /// A background call's result.
        BackgroundResult,
        /// Another session's agent sent it (`send_message`).
        AgentMail,
        /// A cron job's fire.
        Cron,
        /// A webhook's event.
        Webhook,
        /// A plugin's producer.
        Plugin,
        /// A runtime's producer.
        Runtime,
        /// The goal's reminder or control message.
        Goal,
        /// The session's ACP agent starting work on its own.
        AcpAgent,
    }
}

/// One input that came in for a session and was not sent to its model yet.
/// The user's items name their event by `seq`; a producer's items name their
/// message by `message`.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct QueueItem {
    pub kind: QueueItemKind,
    /// When it goes in: `steer` at the running run's next step, `queue`
    /// with the next run.
    pub mode: InputDelivery,
    /// A one-line label: the user's text, or the producer's description,
    /// else its first line. At most 96 characters.
    pub title: String,
    /// The user's item: the seq of its `user_input_admitted` (steered) or
    /// `user_input_queued` event, which `session.recall_input` takes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    /// The user's item: who sent it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<EventOrigin>,
    /// A producer's item: its message, which `session.queue.read` and
    /// `session.queue.dismiss` take.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<ProducerMessageId>,
    /// A producer's item: who sent it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub producer_owner: Option<ProducerOwner>,
    /// Whether `session.recall_input` can take it back into the composer:
    /// the user's steered and queued messages.
    #[serde(default, skip_serializing_if = "is_false")]
    pub take_back: bool,
    /// Whether `session.queue.dismiss` can drop it: the restart notice only.
    #[serde(default, skip_serializing_if = "is_false")]
    pub dismiss: bool,
    /// When the run that takes it starts, while a retry's backoff delays
    /// that run. Absent when nothing delays it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delayed_until: Option<Timestamp>,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

/// The longest a [`QueueItem::title`] gets, in characters.
pub const QUEUE_ITEM_TITLE_MAX_CHARS: usize = 96;

/// `text`'s first non-blank line, trimmed and cut to
/// [`QUEUE_ITEM_TITLE_MAX_CHARS`] with an ellipsis: a [`QueueItem::title`].
#[must_use]
pub fn queue_item_title(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let line: String = line
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    if line.chars().count() <= QUEUE_ITEM_TITLE_MAX_CHARS {
        return line;
    }
    let mut cut: String = line.chars().take(QUEUE_ITEM_TITLE_MAX_CHARS - 1).collect();
    cut.truncate(cut.trim_end().len());
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_is_the_first_line_cut_to_its_limit() {
        assert_eq!(
            queue_item_title("\n  \n  first line  \nsecond"),
            "first line"
        );
        assert_eq!(queue_item_title(""), "");
        let long = "x".repeat(QUEUE_ITEM_TITLE_MAX_CHARS + 10);
        let title = queue_item_title(&long);
        assert_eq!(title.chars().count(), QUEUE_ITEM_TITLE_MAX_CHARS);
        assert!(title.ends_with('…'));
        let exact = "y".repeat(QUEUE_ITEM_TITLE_MAX_CHARS);
        assert_eq!(queue_item_title(&exact), exact);
    }

    #[test]
    fn an_item_of_an_unknown_kind_still_reads() {
        let item: QueueItem = serde_json::from_value(serde_json::json!({
            "kind": "carrier_pigeon",
            "mode": "queue",
            "title": "coo",
            "future_member": 1,
        }))
        .unwrap();
        assert_eq!(item.kind, QueueItemKind::Unknown);
        assert!(!item.take_back && !item.dismiss);
    }
}
