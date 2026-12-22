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
//! reply's, say), still says the earlier one (UX review #7). The session's
//! selection is its settings' (`SessionMeta.settings.model`): a pick of
//! this client's is confirmed once they hold it, and another client's
//! arrives as a `sessions.changed` upsert that moves them
//! ([`DraftPublish::is_foreign_pick`]).

use std::time::Duration;

use cookie_agent_protocol::{RunSelection, SessionModelSettings};

/// How long a draft must stay unchanged before it is published.
pub const DRAFT_PUBLISH_DELAY: Duration = Duration::from_millis(300);

/// Which pick of the draft may still be published, and whether one waits
/// for the daemon to confirm it.
#[derive(Clone, Debug, Default)]
pub struct DraftPublish {
    generation: u64,
    held: bool,
    /// The selection this client last asked the daemon for, boxed to
    /// keep the clients' state small.
    sent: Option<Box<RunSelection>>,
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

    /// The publish of `selection` goes out: the upsert that moves the
    /// session to it is this client's own.
    pub fn sent(&mut self, selection: RunSelection) {
        self.sent = Some(Box::new(selection));
    }

    /// Whether `model`, which an upsert just moved the session's model to,
    /// is another client's pick: not the selection this client last sent,
    /// a fallback a run settled on, or a run that kept a job's choice.
    pub fn is_foreign_pick(&self, model: Option<&SessionModelSettings>) -> bool {
        model.is_some_and(|model| {
            !model.settled_fallback
                && model.choice.is_none()
                && self.sent.as_deref() != Some(&model.selection)
        })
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

    #[test]
    fn an_upsert_is_another_clients_pick_unless_this_client_or_a_run_moved_the_model() {
        use cookie_agent_protocol::{JobModel, RunSelection, SessionModelSettings};
        let selection = |model: &str| -> RunSelection {
            serde_json::from_value(serde_json::json!({
                "agent": "default",
                "model": {"model": model, "variant": null},
            }))
            .unwrap()
        };
        let picked = |model: &str| SessionModelSettings {
            selection: selection(model),
            choice: None,
            settled_fallback: false,
        };
        let mut publish = DraftPublish::default();
        assert!(publish.is_foreign_pick(Some(&picked("openai/a"))));
        publish.sent(selection("openai/a"));
        assert!(
            !publish.is_foreign_pick(Some(&picked("openai/a"))),
            "its own"
        );
        assert!(publish.is_foreign_pick(Some(&picked("openai/b"))));
        let settled = SessionModelSettings {
            settled_fallback: true,
            ..picked("openai/b")
        };
        assert!(!publish.is_foreign_pick(Some(&settled)), "a run settled");
        let kept = SessionModelSettings {
            choice: Some(JobModel {
                model: Some("small_model".into()),
                effort: None,
            }),
            ..picked("openai/b")
        };
        assert!(!publish.is_foreign_pick(Some(&kept)), "a run kept a choice");
        assert!(!publish.is_foreign_pick(None), "a revert");
    }
}
