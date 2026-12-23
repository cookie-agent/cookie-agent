//! The queue box (`docs/site/specs/restart-recovery.md` section 5): the
//! strip above the composer that lists what waits for a session's model,
//! drawn from `SessionMeta::queue` the same way for every kind, in the
//! order the model gets it.

use cookie_agent_protocol::{
    EventOrigin, HeldReason, InputDelivery, Open, ProducerMessageId, QueueItem, QueueItemKind,
    SessionMeta,
};

/// How many rows the strip shows before it folds the rest into `+N more`.
pub const VISIBLE_QUEUE_ROWS: usize = 3;

/// What a click or Enter on a row does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QueueRowAction {
    /// Takes the user's message back into the composer
    /// (`session.recall_input` with this seq).
    TakeBack(u64),
    /// Opens the producer message whole (`session.queue.read`).
    Open(ProducerMessageId),
    /// Nothing: a row that is neither, such as the steered message a
    /// restart carried over.
    None,
}

/// One row of the strip.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QueueRow {
    pub item: QueueItem,
    /// The row's mark: `⏳` for what goes in at the running run's next step,
    /// `⏭` for the user's message queued behind it, and a mark per producer
    /// kind.
    pub glyph: &'static str,
    /// The row's text: the item's title, after who sent it for a producer
    /// whose title does not say.
    pub text: String,
    /// Whether this client sent it.
    pub own: bool,
    pub action: QueueRowAction,
    /// Whether the row offers to dismiss its item: the restart notice only.
    pub dismiss: bool,
}

/// `queue`'s rows, in its order. `own` is this client's origin.
#[must_use]
pub fn queue_rows(queue: &[QueueItem], own: Option<&EventOrigin>) -> Vec<QueueRow> {
    queue
        .iter()
        .map(|item| {
            let action = match (item.kind, item.seq, item.message) {
                (QueueItemKind::User, Some(seq), _) if item.take_back => {
                    QueueRowAction::TakeBack(seq)
                }
                (QueueItemKind::User, ..) => QueueRowAction::None,
                (_, _, Some(message)) => QueueRowAction::Open(message),
                _ => QueueRowAction::None,
            };
            QueueRow {
                glyph: glyph(item),
                text: row_text(item),
                own: item.kind == QueueItemKind::User
                    && own.is_some()
                    && item.origin.as_ref() == own,
                action,
                dismiss: item.dismiss && item.message.is_some(),
                item: item.clone(),
            }
        })
        .collect()
}

/// The mark of `item`'s row.
#[must_use]
pub fn glyph(item: &QueueItem) -> &'static str {
    match item.kind {
        QueueItemKind::User => match item.mode {
            InputDelivery::Steer => "⏳",
            InputDelivery::Queue => "⏭",
        },
        QueueItemKind::RestartNotice => "↻",
        QueueItemKind::SubagentReport => "↩",
        QueueItemKind::BackgroundResult => "⚙",
        QueueItemKind::AgentMail => "✉",
        QueueItemKind::Cron => "⏰",
        QueueItemKind::Webhook => "⚡",
        QueueItemKind::Plugin | QueueItemKind::Runtime => "⇢",
        QueueItemKind::Goal => "◎",
        QueueItemKind::AcpAgent | QueueItemKind::Unknown => "•",
    }
}

/// `item`'s text: its title, after who sent it when the title alone does
/// not say (a plugin's, a runtime's, a cron job's, or a webhook's).
fn row_text(item: &QueueItem) -> String {
    let source = match (&item.kind, item.producer_owner.as_ref()) {
        (
            QueueItemKind::Plugin
            | QueueItemKind::Runtime
            | QueueItemKind::Cron
            | QueueItemKind::Webhook,
            Some(owner),
        ) => owner.source().map(ToString::to_string),
        _ => None,
    };
    match source {
        Some(source) if !item.title.starts_with(&source) => format!("{source} · {}", item.title),
        _ => item.title.clone(),
    }
}

/// How many of `count` rows the strip shows, and how many `+N more` folds:
/// up to [`VISIBLE_QUEUE_ROWS`] rows, and when there are more, one fewer
/// row and the fold in its place, so the strip never grows past its cap.
#[must_use]
pub const fn visible_rows(count: usize) -> (usize, usize) {
    if count <= VISIBLE_QUEUE_ROWS {
        (count, 0)
    } else {
        (VISIBLE_QUEUE_ROWS - 1, count - (VISIBLE_QUEUE_ROWS - 1))
    }
}

/// Whether a daemon restart interrupted `meta`'s session: it is held as
/// `restarted`, or listed so before this daemon adopted it. The session
/// list shows it with its own mark, not the pause of the other holds.
#[must_use]
pub fn interrupted_by_restart(meta: &SessionMeta) -> bool {
    matches!(meta.held, Some(Open::Known(HeldReason::Restarted { .. })))
}

/// The held banner's line: why the session is held, `Interrupted by a
/// daemon restart` for a restart. A session whose agent is gone says what
/// goes on with it: for a root, picking another agent; for a `subagent`,
/// nothing it can do, but its parent can read its result or delegate anew.
#[must_use]
pub fn held_banner(reason: &Open<HeldReason>, subagent: bool) -> String {
    match reason {
        Open::Known(HeldReason::Restarted { .. }) => "Interrupted by a daemon restart".to_owned(),
        Open::Known(HeldReason::AgentMissing { agent }) if subagent => format!(
            "Agent `{agent}` was deleted. Its parent can use read_subagent_result \
             or delegate anew"
        ),
        Open::Known(HeldReason::AgentMissing { agent }) => {
            format!("Agent `{agent}` no longer exists. Pick another agent to go on")
        }
        reason => format!("Held — {}", crate::held::reason_label(reason)),
    }
}

#[cfg(test)]
mod tests {
    use cookie_agent_protocol::{
        ProducerName, ProducerOwner, ProducerSource, RestartHow, SessionId,
    };

    use super::*;

    fn user(seq: u64, mode: InputDelivery, take_back: bool, origin: &str) -> QueueItem {
        QueueItem {
            kind: QueueItemKind::User,
            mode,
            title: format!("message {seq}"),
            seq: Some(seq),
            origin: Some(EventOrigin::new(origin).unwrap()),
            message: None,
            producer_owner: None,
            take_back,
            dismiss: false,
            delayed_until: None,
        }
    }

    fn producer(kind: QueueItemKind, owner: ProducerOwner, dismiss: bool) -> QueueItem {
        QueueItem {
            kind,
            mode: InputDelivery::Queue,
            title: "a line".to_owned(),
            seq: None,
            origin: None,
            message: Some(ProducerMessageId::new_v7()),
            producer_owner: Some(owner),
            take_back: false,
            dismiss,
            delayed_until: None,
        }
    }

    #[test]
    fn only_the_users_rows_take_back_and_only_the_notice_dismisses() {
        let notice = producer(
            QueueItemKind::RestartNotice,
            ProducerOwner::Restart {},
            true,
        );
        let report = producer(
            QueueItemKind::SubagentReport,
            ProducerOwner::Subagent {
                session_id: SessionId::new_v7(),
            },
            false,
        );
        let queue = [
            notice.clone(),
            user(4, InputDelivery::Steer, true, "client:tui"),
            report.clone(),
            user(7, InputDelivery::Queue, true, "client:web"),
            user(9, InputDelivery::Queue, false, "client:tui"),
        ];
        let own = EventOrigin::new("client:tui").unwrap();
        let rows = queue_rows(&queue, Some(&own));
        assert_eq!(
            rows.iter().map(|row| row.action).collect::<Vec<_>>(),
            [
                QueueRowAction::Open(notice.message.unwrap()),
                QueueRowAction::TakeBack(4),
                QueueRowAction::Open(report.message.unwrap()),
                QueueRowAction::TakeBack(7),
                QueueRowAction::None,
            ]
        );
        assert_eq!(
            rows.iter().map(|row| row.dismiss).collect::<Vec<_>>(),
            [true, false, false, false, false]
        );
        assert_eq!(
            rows.iter().map(|row| row.own).collect::<Vec<_>>(),
            [false, true, false, false, true]
        );
        // The queue's order is the rows' order.
        assert_eq!(
            rows.iter().map(|row| row.item.clone()).collect::<Vec<_>>(),
            queue
        );
    }

    #[test]
    fn a_steer_and_a_queued_message_have_different_marks() {
        assert_ne!(
            glyph(&user(1, InputDelivery::Steer, true, "client:tui")),
            glyph(&user(1, InputDelivery::Queue, true, "client:tui"))
        );
    }

    #[test]
    fn a_plugins_row_says_which_plugin() {
        let owner = ProducerOwner::external(
            ProducerSource::new("plugin:jobs").unwrap(),
            ProducerName::new("jobs").unwrap(),
        );
        let rows = queue_rows(&[producer(QueueItemKind::Plugin, owner, false)], None);
        assert!(rows[0].text.contains("plugin:jobs"));
        assert!(rows[0].text.contains("a line"));
    }

    #[test]
    fn the_strip_folds_what_does_not_fit_into_one_row() {
        assert_eq!(visible_rows(0), (0, 0));
        assert_eq!(visible_rows(VISIBLE_QUEUE_ROWS), (VISIBLE_QUEUE_ROWS, 0));
        assert_eq!(
            visible_rows(VISIBLE_QUEUE_ROWS + 1),
            (VISIBLE_QUEUE_ROWS - 1, 2)
        );
        assert_eq!(
            visible_rows(10),
            (VISIBLE_QUEUE_ROWS - 1, 10 - (VISIBLE_QUEUE_ROWS - 1))
        );
    }

    #[test]
    fn a_restart_hold_is_told_apart_from_the_other_holds() {
        let restarted = Open::Known(HeldReason::Restarted {
            how: RestartHow::Unknown,
            background_calls: 0,
            subagents: 0,
        });
        let stopped = Open::Known(HeldReason::Stopped {});
        assert_ne!(held_banner(&restarted, false), held_banner(&stopped, false));
        assert!(held_banner(&stopped, false).contains(&crate::held::reason_label(&stopped)));
    }

    #[test]
    fn a_missing_agent_is_named_and_a_subagents_banner_differs_from_a_roots() {
        let agent = cookie_agent_protocol::AgentId::new("reviewer").unwrap();
        let missing = Open::Known(HeldReason::AgentMissing {
            agent: agent.clone(),
        });
        assert_eq!(crate::held::missing_agent(&missing), Some(&agent));
        assert_eq!(
            crate::held::missing_agent(&Open::Known(HeldReason::Stopped {})),
            None
        );
        for subagent in [false, true] {
            assert!(held_banner(&missing, subagent).contains("`reviewer`"));
        }
        assert_ne!(held_banner(&missing, false), held_banner(&missing, true));
    }
}
