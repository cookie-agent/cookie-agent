//! A session's model-selection draft, shared with the daemon's other
//! clients: a pick is published as the session's selection once it settles,
//! [`DRAFT_PUBLISH_DELAY`] after the last change, so cycling through agents
//! or variants publishes only where it stops. A pick another client makes
//! meanwhile wins: the unsent pick yields, and the draft follows the
//! session's latest selection.
//!
//! The client owns the clock: it waits the delay itself and then asks
//! whether its publish is still the latest.
//!
//! Until the daemon confirms it, a pick is held: the draft keeps it while
//! the session's selection, which other events bring along (a streaming
//! reply's, say), still says the earlier one (UX review #7).

use std::time::Duration;

use cookie_agent_protocol::{EventOrigin, EventPayload, EventSubscriptionMessage, SessionId};
use cookie_agent_protocol_transport::ClientDelivery;

/// How long a draft must stay unchanged before it is published.
pub const DRAFT_PUBLISH_DELAY: Duration = Duration::from_millis(300);

/// Which pick of the draft may still be published, and whether one waits
/// for the daemon to confirm it.
#[derive(Clone, Copy, Debug, Default)]
pub struct DraftPublish {
    generation: u64,
    held: bool,
}

impl DraftPublish {
    /// The draft changed: returns the generation its publish, due after
    /// [`DRAFT_PUBLISH_DELAY`], carries. An earlier pending publish no
    /// longer goes out. The pick is held until it is confirmed.
    pub fn schedule(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.held = true;
        self.generation
    }

    /// Whether the publish of `generation` is still the latest pick.
    pub fn is_current(&self, generation: u64) -> bool {
        generation == self.generation
    }

    /// Another client picked: the pending publish, if any, yields, and the
    /// draft follows the session again.
    pub fn yield_to_foreign_pick(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.held = false;
    }

    /// Whether a pick of this client's waits to become the session's
    /// selection, so the draft must keep it rather than follow the session.
    pub fn holds_pick(&self) -> bool {
        self.held
    }

    /// The draft and the session's selection are one again (the daemon
    /// confirmed the pick, or the session changed): nothing is held.
    pub fn release(&mut self) {
        self.held = false;
    }

    /// The publish of `generation` failed, or was dropped: a later pick
    /// stays held, this one does not.
    pub fn failed(&mut self, generation: u64) {
        if self.is_current(generation) {
            self.held = false;
        }
    }
}

/// The selection a session's draft should show: the session's own, unless
/// `publish` holds a pick of this client's that it does not match yet.
/// Releases the hold once the two agree.
pub fn draft_to_show<'a, T: PartialEq>(
    publish: &mut DraftPublish,
    draft: Option<&'a T>,
    session: Option<&'a T>,
) -> Option<&'a T> {
    if publish.holds_pick() {
        if session.is_some() && session == draft {
            publish.release();
        }
        return draft;
    }
    session.or(draft)
}

/// Whether `delivery` is a live model pick in the `viewed` session by this
/// client, whose origin is `own_origin`: the daemon confirming its pick.
pub fn is_own_model_pick(
    delivery: &ClientDelivery,
    viewed: Option<SessionId>,
    own_origin: Option<&EventOrigin>,
) -> bool {
    let ClientDelivery::Live { message, .. } = delivery else {
        return false;
    };
    let EventSubscriptionMessage::Event { event } = message.as_ref() else {
        return false;
    };
    matches!(&event.payload, EventPayload::SessionModelSelected { .. })
        && Some(event.session_id) == viewed
        && own_origin.is_some()
        && event.origin.as_ref() == own_origin
}

/// Whether `delivery` is a live model pick in the `viewed` session by a
/// client other than the one whose origin is `own_origin`.
pub fn is_foreign_model_pick(
    delivery: &ClientDelivery,
    viewed: Option<SessionId>,
    own_origin: Option<&EventOrigin>,
) -> bool {
    let ClientDelivery::Live { message, .. } = delivery else {
        return false;
    };
    let EventSubscriptionMessage::Event { event } = message.as_ref() else {
        return false;
    };
    matches!(&event.payload, EventPayload::SessionModelSelected { .. })
        && Some(event.session_id) == viewed
        && event.origin.as_ref() != own_origin
}

#[cfg(test)]
mod tests {
    use super::{DraftPublish, draft_to_show};

    #[test]
    fn a_pick_holds_until_the_session_selects_it() {
        let mut publish = DraftPublish::default();
        let (old, new) = ("model-a", "model-b");
        // Nothing held: the draft follows the session.
        assert_eq!(
            draft_to_show(&mut publish, Some(&new), Some(&old)),
            Some(&old)
        );
        // Picked, the session still on the old model as events stream in:
        // the pick stays, before and after its publish goes out.
        let generation = publish.schedule();
        assert_eq!(
            draft_to_show(&mut publish, Some(&new), Some(&old)),
            Some(&new)
        );
        assert_eq!(
            draft_to_show(&mut publish, Some(&new), Some(&old)),
            Some(&new)
        );
        // The session selected it: confirmed, and the draft follows again.
        assert_eq!(
            draft_to_show(&mut publish, Some(&new), Some(&new)),
            Some(&new)
        );
        assert!(!publish.holds_pick());
        assert_eq!(
            draft_to_show(&mut publish, Some(&new), Some(&old)),
            Some(&old)
        );
        // A publish that failed lets go of its pick, but not of a later one.
        let first = publish.schedule();
        let second = publish.schedule();
        publish.failed(first);
        assert!(publish.holds_pick());
        publish.failed(second);
        assert!(!publish.holds_pick());
        let _ = generation;
    }

    #[test]
    fn only_the_last_pick_publishes_and_a_foreign_pick_cancels_it() {
        let mut publish = DraftPublish::default();
        let first = publish.schedule();
        let second = publish.schedule();
        assert!(!publish.is_current(first));
        assert!(publish.is_current(second));
        publish.yield_to_foreign_pick();
        assert!(!publish.is_current(second));
        assert!(!publish.holds_pick(), "another client's pick wins");
        let third = publish.schedule();
        assert!(publish.is_current(third));
    }
}
