//! The bar's `✋ N` badge: how many other sessions wait for the user (an
//! approval or a question in them or below them). A click opens the one
//! that waited last.

use cookie_agent_protocol::SessionOrigin;

use super::*;

impl App {
    /// The root sessions outside the viewed tree that wait for the user,
    /// the latest first.
    pub(in crate::ui) fn waiting_elsewhere(&self) -> Vec<SessionId> {
        let viewed_root = self
            .selected
            .map(|session_id| self.permission_mode_root(session_id));
        let mut waiting = self
            .sessions
            .iter()
            .filter(|session| {
                matches!(session.origin, SessionOrigin::Root)
                    && !session.needs_you.is_empty()
                    && Some(session.session_id) != viewed_root
            })
            .collect::<Vec<_>>();
        waiting.sort_by_key(|session| std::cmp::Reverse(session.last_activity));
        waiting
            .into_iter()
            .map(|session| session.session_id)
            .collect()
    }

    /// The badge's text, while another session waits for the user.
    pub(super) fn waiting_badge(&self) -> Option<String> {
        let count = self.waiting_elsewhere().len();
        (count > 0).then(|| format!("✋ {count}"))
    }

    /// A click on the badge: opens the session that waited last.
    pub(in crate::ui) fn open_first_waiting(&mut self) {
        if let Some(&session_id) = self.waiting_elsewhere().first() {
            self.open_session(session_id);
        }
    }
}
