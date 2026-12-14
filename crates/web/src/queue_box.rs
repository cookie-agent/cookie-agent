//! The queue box on the page (`docs/site/specs/restart-recovery.md`
//! section 5): what each row of the strip above the composer offers, its
//! mark, and how much of the strip shows. The rows themselves come from
//! `cookie_agent_client_state::queue_box`.

use cookie_agent_client_state::queue_box::{QueueRow, QueueRowAction, visible_rows};
use cookie_agent_protocol::{InputDelivery, ProducerMessageId, QueueItemKind};
use jiff::Timestamp;

use crate::icons::Icon;

/// What a row offers.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Controls {
    /// Edit: takes the user's message back into the composer
    /// (`session.recall_input` with this seq).
    pub take_back: Option<u64>,
    /// Opens the producer's message whole (`session.queue.read`).
    pub open: Option<ProducerMessageId>,
    /// Dismisses it (`session.queue.dismiss`): the restart notice only.
    pub dismiss: Option<ProducerMessageId>,
    /// Send now: takes a queued message of the user's back and sends it
    /// again as a steer, which goes in at the running run's next step.
    pub send_now: Option<u64>,
}

/// What `row` offers: the user's messages are taken back, every other
/// message opens, and only the restart notice is dismissed.
#[must_use]
pub fn controls(row: &QueueRow) -> Controls {
    let (take_back, open) = match row.action {
        QueueRowAction::TakeBack(seq) => (Some(seq), None),
        QueueRowAction::Open(message) => (None, Some(message)),
        QueueRowAction::None => (None, None),
    };
    Controls {
        take_back,
        open,
        dismiss: row.dismiss.then_some(row.item.message).flatten(),
        send_now: take_back.filter(|_| row.item.mode == InputDelivery::Queue),
    }
}

/// How many of `count` rows show, and how many a `+N more` folds: every row
/// once the user expanded the strip, else the strip's limit.
#[must_use]
pub const fn shown(count: usize, expanded: bool) -> (usize, usize) {
    if expanded {
        (count, 0)
    } else {
        visible_rows(count)
    }
}

/// Whether `row` goes in at the running run's next step, which its tag
/// shows in the accent.
#[must_use]
pub fn steered(row: &QueueRow) -> bool {
    row.item.mode == InputDelivery::Steer
}

/// The row's mark and its tag: what kind of input waits.
#[must_use]
pub fn mark(row: &QueueRow) -> (Icon, &'static str) {
    mark_of(row.item.kind, row.item.mode)
}

/// The mark and the tag of an input of `kind` that goes in by `mode`.
#[must_use]
pub fn mark_of(kind: QueueItemKind, mode: InputDelivery) -> (Icon, &'static str) {
    match kind {
        QueueItemKind::User if mode == InputDelivery::Steer => {
            (icondata::LuCornerDownRight, "Steer")
        }
        QueueItemKind::User => (icondata::LuClock, "Queued"),
        QueueItemKind::RestartNotice => (icondata::LuPowerOff, "Restart"),
        QueueItemKind::SubagentReport => (icondata::LuBot, "Report"),
        QueueItemKind::BackgroundResult => (icondata::LuHourglass, "Result"),
        QueueItemKind::AgentMail => (icondata::LuMail, "Message"),
        QueueItemKind::Cron => (icondata::LuCalendarClock, "Cron"),
        QueueItemKind::Webhook => (icondata::LuWebhook, "Webhook"),
        QueueItemKind::Plugin => (icondata::LuPlug, "Plugin"),
        QueueItemKind::Runtime => (icondata::LuPlug, "Runtime"),
        QueueItemKind::Goal => (icondata::LuTarget, "Goal"),
        QueueItemKind::AcpAgent => (icondata::LuSparkles, "Agent"),
        QueueItemKind::Unknown => (icondata::LuInbox, "Input"),
    }
}

/// When the run that takes `row` starts, while a retry's backoff delays it:
/// `in 2 minutes`; nothing once that time has come.
#[must_use]
pub fn delay(row: &QueueRow, now: Timestamp) -> Option<String> {
    let until = row.item.delayed_until?;
    (until > now).then(|| cookie_agent_client_state::cron::until(until, now))
}

/// A key that tells `row` apart from the strip's other rows, and changes
/// when what it shows does.
#[must_use]
pub fn key(row: &QueueRow) -> String {
    format!(
        "{:?}/{:?}/{:?}/{:?}/{}/{}/{:?}",
        row.item.kind,
        row.item.mode,
        row.item.seq,
        row.item.message,
        row.dismiss,
        row.text,
        row.item.delayed_until
    )
}

#[cfg(test)]
mod tests {
    use cookie_agent_client_state::queue_box::{VISIBLE_QUEUE_ROWS, queue_rows};
    use cookie_agent_protocol::{EventOrigin, ProducerOwner, QueueItem, SessionId};

    use super::*;

    fn user(seq: u64, mode: InputDelivery) -> QueueItem {
        QueueItem {
            kind: QueueItemKind::User,
            mode,
            title: format!("message {seq}"),
            seq: Some(seq),
            origin: Some(EventOrigin::new("client:web").unwrap()),
            message: None,
            producer_owner: None,
            take_back: true,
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

    fn subagent() -> ProducerOwner {
        ProducerOwner::Subagent {
            session_id: SessionId::new_v7(),
        }
    }

    #[test]
    fn the_users_rows_go_back_the_others_open_and_only_the_notice_dismisses() {
        let notice = producer(
            QueueItemKind::RestartNotice,
            ProducerOwner::Restart {},
            true,
        );
        let report = producer(QueueItemKind::SubagentReport, subagent(), false);
        let result = producer(QueueItemKind::BackgroundResult, subagent(), false);
        let queue = [
            notice.clone(),
            user(3, InputDelivery::Steer),
            report.clone(),
            result.clone(),
            user(8, InputDelivery::Queue),
        ];
        let own = EventOrigin::new("client:web").unwrap();
        let controls: Vec<Controls> = queue_rows(&queue, Some(&own))
            .iter()
            .map(controls)
            .collect();
        assert_eq!(
            controls,
            [
                Controls {
                    take_back: None,
                    open: notice.message,
                    dismiss: notice.message,
                    send_now: None,
                },
                Controls {
                    take_back: Some(3),
                    ..Controls::default()
                },
                Controls {
                    open: report.message,
                    ..Controls::default()
                },
                Controls {
                    open: result.message,
                    ..Controls::default()
                },
                Controls {
                    take_back: Some(8),
                    send_now: Some(8),
                    ..Controls::default()
                },
            ]
        );
    }

    #[test]
    fn a_users_message_that_cannot_go_back_offers_nothing() {
        let mut carried = user(5, InputDelivery::Queue);
        carried.take_back = false;
        let rows = queue_rows(&[carried], None);
        assert_eq!(controls(&rows[0]), Controls::default());
    }

    #[test]
    fn more_rows_than_fit_fold_until_the_strip_is_expanded() {
        let many = VISIBLE_QUEUE_ROWS + 2;
        let (rows, more) = shown(many, false);
        assert!(rows < many);
        assert_eq!(rows + more, many);
        assert_eq!(shown(many, true), (many, 0));
        // Rows that fit show whole either way.
        assert_eq!(shown(VISIBLE_QUEUE_ROWS, false), (VISIBLE_QUEUE_ROWS, 0));
        assert_eq!(shown(0, true), (0, 0));
    }

    #[test]
    fn each_kind_has_its_own_mark_and_a_steer_differs_from_a_queued_message() {
        let steer = &queue_rows(&[user(1, InputDelivery::Steer)], None)[0];
        let queued = &queue_rows(&[user(1, InputDelivery::Queue)], None)[0];
        assert!(steered(steer) && !steered(queued));
        assert_ne!(mark(steer).1, mark(queued).1);
        let notice = &queue_rows(
            &[producer(
                QueueItemKind::RestartNotice,
                ProducerOwner::Restart {},
                true,
            )],
            None,
        )[0];
        let report = &queue_rows(
            &[producer(QueueItemKind::SubagentReport, subagent(), false)],
            None,
        )[0];
        assert_ne!(mark(notice).1, mark(report).1);
        assert_ne!(mark(notice).1, mark(queued).1);
    }

    #[test]
    fn a_delay_shows_until_its_run_starts() {
        let now = Timestamp::from_second(1_000_000).unwrap();
        let mut item = user(1, InputDelivery::Queue);
        assert_eq!(delay(&queue_rows(&[item.clone()], None)[0], now), None);
        item.delayed_until = Some(Timestamp::from_second(1_000_120).unwrap());
        let row = &queue_rows(&[item], None)[0];
        assert!(delay(row, now).is_some());
        assert_eq!(delay(row, Timestamp::from_second(1_000_120).unwrap()), None);
    }

    #[test]
    fn a_rows_key_follows_what_it_shows() {
        let item = user(1, InputDelivery::Steer);
        let mut moved = item.clone();
        moved.mode = InputDelivery::Queue;
        let rows = queue_rows(&[item, moved], None);
        assert_ne!(key(&rows[0]), key(&rows[1]));
    }
}
