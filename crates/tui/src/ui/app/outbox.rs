//! The TUI's side of the outbox (`docs/site/specs/send-feedback.md`). A
//! sent message shows at once at the end of its transcript as a dimmed
//! *You* block whose last line says where it is, goes out from
//! [`StateStore::outbox`](crate::state::StateStore) under a key every retry
//! reuses, and is never lost: one the daemon did not take waits with
//! retry and edit until the user decides.

use cookie_agent_client_state::outbox::{Message, OutgoingState, Phase};
use cookie_agent_client_state::send::Unsent;
use cookie_agent_protocol::{
    ClientRunId, RunSelection, SessionCreateResult, SessionId, SessionSubmitInputResult,
};

use super::*;

/// What the bar says of the viewed session's messages on their way.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::ui) enum OutboxBar {
    Sending,
    Slow,
}

/// What a not-sent message's state line offers to a click.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::ui) enum OutgoingAction {
    Retry,
    Edit,
}

/// Where a pending message's action sits among the notice lines: its
/// line, its columns, and the message by its place in the outbox.
#[derive(Clone, Copy, Debug)]
pub(in crate::ui) struct OutgoingSpot {
    pub(in crate::ui) line: usize,
    pub(in crate::ui) x: u16,
    pub(in crate::ui) width: u16,
    pub(in crate::ui) index: usize,
    pub(in crate::ui) action: OutgoingAction,
}

/// A pending message's action on screen this frame.
#[derive(Clone, Copy, Debug)]
pub(in crate::ui) struct OutgoingHit {
    pub(in crate::ui) rect: Rect,
    pub(in crate::ui) index: usize,
    pub(in crate::ui) action: OutgoingAction,
}

impl App {
    /// Sends `message` through the outbox: to its session now, or, with
    /// `create`, once the session it starts exists.
    pub(super) fn send_through_outbox(&mut self, message: Message, create: Option<RunSelection>) {
        let key = message.key.clone();
        let session_id = message.session;
        let starts_run = session_id
            .and_then(|session_id| self.store.sessions.get(&session_id))
            .is_none_or(|state| state.active_run.is_none());
        let creating = self.creating_root_session();
        self.store.outbox.push(message);
        match (session_id, create) {
            (Some(session_id), _) => {
                if starts_run {
                    self.track_fallback_reset(session_id, &key);
                }
                self.deliver(&key);
            }
            // A session already on its way takes this message too.
            (None, _) if creating => {}
            (None, Some(selection)) => self.spawn_root_session(selection),
            (None, None) => self
                .store
                .outbox
                .failed(&key, "no session to send it to: pick an agent and model"),
        }
    }

    /// Whether a new root session is being created for messages waiting
    /// on it.
    pub(super) fn creating_root_session(&self) -> bool {
        self.uploads_wait_for_session()
            || self
                .store
                .outbox
                .entries()
                .iter()
                .any(|entry| entry.session.is_none() && entry.state == OutgoingState::Creating)
    }

    /// Sends, or sends again, the outbox's message `key`: the same key, so
    /// a daemon that took it before answers with what it did.
    pub(super) fn deliver(&mut self, key: &ClientRunId) {
        let Some(params) = self.store.outbox.resend(key) else {
            return;
        };
        let session_id = params.session;
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        let key = key.clone();
        let draft_generation = self.draft_generation;
        self.spawn_rpc(async move {
            let result = cookie_agent_client_state::send::submit_input(Some(&client), params).await;
            let _ = updates.send(RpcUpdate::SendFinished {
                session_id,
                key,
                draft_generation,
                result,
            });
        });
    }

    /// The daemon answered a send, or the send failed.
    pub(super) fn finish_send(
        &mut self,
        session_id: SessionId,
        key: ClientRunId,
        draft_generation: u64,
        result: Result<SessionSubmitInputResult, Unsent>,
    ) {
        match &result {
            Ok(SessionSubmitInputResult::Started { .. }) => self.acknowledge_fallback_reset(
                session_id,
                &key,
                Some(draft_generation),
                false,
                None,
            ),
            Err(unsent) if unsent.connection_lost() => {}
            _ => {
                self.pending_fallback_resets.remove(&key);
            }
        }
        match cookie_agent_client_state::ownership::owned_after_send(&result) {
            // A settled subagent shown as a snapshot goes live.
            Some(true) if self.owned_sessions.insert(session_id) => {
                self.subscribe_session(session_id, SubscribeIntent::Follow);
            }
            Some(false) => self.classify_again_background(session_id),
            _ => {}
        }
        let refused = result
            .as_ref()
            .err()
            .filter(|unsent| !unsent.connection_lost())
            .map(|unsent| unsent.describe(ToString::to_string));
        let handled = cookie_agent_client_state::send::record(
            &mut self.store.outbox,
            &key,
            result,
            ToString::to_string,
        );
        if let Some(reason) = handled {
            self.status = reason;
        }
        if let Some(error) = refused {
            self.session_errors.record(&error);
            self.status = "a message was not sent: retry or edit it".into();
        }
        // Its record may have come before the answer.
        self.store.outbox.settle(&self.store.sessions);
    }

    /// Sends again what a lost connection left unanswered or unsent.
    pub(in crate::ui) fn resend_outbox(&mut self) {
        for key in self.store.outbox.to_resend() {
            self.deliver(&key);
        }
    }

    /// Fails the messages nothing was heard of in time. Returns whether
    /// any changed.
    pub(in crate::ui) fn expire_outbox(&mut self) -> bool {
        let now = jiff::Timestamp::now();
        self.store.outbox.due(now) && self.store.outbox.expire(now)
    }

    /// Creates the new root session messages and files wait on, in the
    /// background: the TUI takes keys meanwhile.
    pub(super) fn spawn_root_session(&mut self, selection: RunSelection) {
        let agent = selection.agent.clone();
        let params = self.root_session_params(selection);
        let client = self.client.clone();
        let updates = self.rpc_updates_tx.clone();
        self.spawn_rpc(async move {
            let result = client
                .create_session(params)
                .await
                .map(Box::new)
                .map_err(|error| error.to_string());
            let _ = updates.send(RpcUpdate::RootSessionCreated { agent, result });
        });
    }

    /// The session messages waited on exists, or could not be created.
    pub(super) fn finish_root_session(
        &mut self,
        agent: cookie_agent_protocol::AgentId,
        result: Result<Box<SessionCreateResult>, String>,
    ) {
        let waiting: Vec<ClientRunId> = self
            .store
            .outbox
            .entries()
            .iter()
            .filter(|entry| entry.session.is_none() && entry.state == OutgoingState::Creating)
            .map(|entry| entry.key.clone())
            .collect();
        match result {
            Ok(result) => {
                let session_id = result.session.session_id;
                // It opens unless the user went on to another session
                // meanwhile; the message goes to it either way.
                let viewing = self.new_session_draft.is_some() || self.selected.is_none();
                self.adopt_root_session(&agent, *result, viewing);
                self.session_for_waiting_uploads(Some(session_id));
                for (index, key) in waiting.iter().enumerate() {
                    self.store.outbox.created(key, session_id);
                    if index == 0 && viewing {
                        self.track_fallback_reset(session_id, key);
                    }
                    self.deliver(key);
                }
            }
            Err(error) => {
                self.session_for_waiting_uploads(None);
                for key in &waiting {
                    self.store
                        .outbox
                        .failed(key, format!("couldn't create the session: {error}"));
                }
                self.show_error(error);
            }
        }
    }

    /// The viewed session's message the user can still take back: the
    /// newest one the daemon has been slow to answer.
    fn slow_outgoing(&self) -> Option<ClientRunId> {
        let viewed = self.viewed_session();
        let now = jiff::Timestamp::now();
        self.store
            .outbox
            .entries()
            .iter()
            .rev()
            .find(|entry| entry.session == viewed && matches!(entry.phase(now), Phase::Slow { .. }))
            .map(|entry| entry.key.clone())
    }

    /// What the bar says of the viewed session's messages on their way:
    /// *daemon slow* once one has waited past the slow mark, else *sending*
    /// while one is on its way.
    pub(in crate::ui) fn outbox_bar(&self) -> Option<OutboxBar> {
        let viewed = self.viewed_session();
        let now = jiff::Timestamp::now();
        let mut bar = None;
        for entry in self.store.outbox.entries() {
            if entry.session != viewed {
                continue;
            }
            match entry.phase(now) {
                Phase::Slow { .. } => return Some(OutboxBar::Slow),
                Phase::Creating { .. }
                | Phase::Sending { .. }
                | Phase::Waiting { .. }
                | Phase::Preparing { .. } => bar = Some(OutboxBar::Sending),
                Phase::Offline | Phase::Failed { .. } => {}
            }
        }
        bar
    }

    /// How many of the viewed session's messages wait on the user.
    pub(in crate::ui) fn unsent_count(&self) -> usize {
        let viewed = self.viewed_session();
        self.store
            .outbox
            .entries()
            .iter()
            .filter(|entry| entry.session == viewed && entry.phase(jiff::Timestamp::now()).unsent())
            .count()
    }

    /// The viewed session's newest message that waits on the user.
    fn unsent_outgoing(&self) -> Option<ClientRunId> {
        let viewed = self.viewed_session();
        self.store
            .outbox
            .entries()
            .iter()
            .rev()
            .find(|entry| {
                entry.session == viewed
                    && matches!(
                        entry.state,
                        OutgoingState::Failed { .. } | OutgoingState::Offline
                    )
            })
            .map(|entry| entry.key.clone())
    }

    /// What Esc takes back into an empty composer: the viewed session's
    /// newest message the daemon has been slow to answer.
    pub(super) fn take_back_target(&self) -> Option<ClientRunId> {
        if !self.input.as_str().is_empty() || !self.attachments.is_empty() {
            return None;
        }
        self.slow_outgoing()
    }

    /// What `r` or `e` does in an empty composer with a message not sent
    /// on screen: retries or edits the newest one.
    pub(super) fn unsent_key_target(
        &self,
        key: &KeyEvent,
    ) -> Option<(ClientRunId, OutgoingAction)> {
        let action = match key.code {
            KeyCode::Char('r') => OutgoingAction::Retry,
            KeyCode::Char('e') => OutgoingAction::Edit,
            _ => return None,
        };
        if !key.modifiers.is_empty()
            || !self.input.as_str().is_empty()
            || !self.attachments.is_empty()
        {
            return None;
        }
        Some((self.unsent_outgoing()?, action))
    }

    /// A click on a pending message's action, by its place in the outbox.
    pub(super) fn act_on_outgoing(&mut self, index: usize, action: OutgoingAction) {
        let Some(key) = self
            .store
            .outbox
            .entries()
            .get(index)
            .map(|entry| entry.key.clone())
        else {
            return;
        };
        self.act_on_outgoing_key(&key, action);
    }

    pub(super) fn act_on_outgoing_key(&mut self, key: &ClientRunId, action: OutgoingAction) {
        match action {
            OutgoingAction::Retry => self.retry_outgoing(key),
            OutgoingAction::Edit => self.edit_outgoing(key),
        }
    }

    /// Sends a message again with its key; one whose session could not be
    /// created asks for the session again.
    fn retry_outgoing(&mut self, key: &ClientRunId) {
        let Some(entry) = self.store.outbox.get(key).cloned() else {
            return;
        };
        if entry.session.is_some() {
            self.deliver(key);
            self.status = "sending the message again".into();
            return;
        }
        let create = self
            .new_session_draft
            .clone()
            .or_else(|| self.validated_draft_selection());
        self.send_through_outbox(
            Message {
                key: entry.key,
                session: None,
                content: entry.content,
                input: entry.input,
                mode: entry.mode,
                selection: entry.selection,
                reset_fallback: entry.reset_fallback,
            },
            create,
        );
    }

    /// Takes a message out of the outbox and puts it back in the composer.
    pub(super) fn edit_outgoing(&mut self, key: &ClientRunId) {
        let Some(entry) = self.store.outbox.remove(key) else {
            return;
        };
        let text = entry.text();
        let input = if entry.input.text.is_empty() && entry.input.files.is_empty() {
            crate::state::ComposerInput::text(text)
        } else {
            entry.input
        };
        self.restore_composer(vec![input]);
        self.pending_fallback_resets.remove(key);
        self.status = "the message is back in the composer".into();
    }

    /// What the pending messages' clocks show, so they draw again as it
    /// changes.
    pub(super) fn outbox_clock_label(&self) -> Option<String> {
        if self.store.outbox.is_empty() {
            return None;
        }
        let now = jiff::Timestamp::now();
        Some(
            self.store
                .outbox
                .entries()
                .iter()
                .map(|entry| {
                    let phase = entry.phase(now);
                    let seconds = match &phase {
                        Phase::Creating { elapsed }
                        | Phase::Sending { elapsed }
                        | Phase::Waiting { elapsed }
                        | Phase::Slow { elapsed }
                        | Phase::Preparing { elapsed, .. } => elapsed.as_secs(),
                        Phase::Offline | Phase::Failed { .. } => 0,
                    };
                    format!("{:?}{seconds}", std::mem::discriminant(&phase))
                })
                .collect::<Vec<_>>()
                .join("|"),
        )
    }
}
