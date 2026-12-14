//! The outbox: messages this client sent that the session has not recorded
//! yet (`docs/site/specs/send-feedback.md`). A message stays on screen from
//! the moment it is sent, in a state that tells the truth, until the
//! daemon's record of it replaces it: matched by the key the client chose
//! for it, which every retry reuses, so it is never shown or run twice.
//!
//! The outbox lives beside the session projections, not in them, so
//! evicting a session never drops a message the user still has to decide
//! about.

use std::{collections::HashMap, time::Duration};

use cookie_agent_protocol::{
    ClientRunId, InputDelivery, Open, RunId, RunPreparingStage, RunSelection, SessionId,
    SessionSubmitInputParams, SessionSubmitInputResult, UserContent,
};

use crate::{ComposerInput, SessionState};

/// How long a message reads as just sent before it says it waits.
pub const WAITING_AFTER: Duration = Duration::from_millis(1500);
/// How long a message waits before the client calls the daemon slow.
pub const SLOW_AFTER: Duration = Duration::from_secs(10);
/// How long a message may go without an answer or a sign of the daemon
/// preparing it before it reads as not sent. A retry reuses its key, so
/// sending it again can't run it twice if the daemon got it after all.
pub const SEND_DEADLINE: Duration = Duration::from_secs(30);

/// One message on its way.
#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct Outgoing {
    /// The key the daemon records it under (`client_run_id`), chosen once
    /// and reused by every retry.
    pub key: ClientRunId,
    /// `None` while the session is being created for it.
    pub session: Option<SessionId>,
    /// What is sent.
    pub content: UserContent,
    /// What Edit puts back in the composer: the content's text and files,
    /// or nothing for a message the composer did not write (a skill's).
    pub input: ComposerInput,
    pub mode: InputDelivery,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<RunSelection>,
    #[serde(default)]
    pub reset_fallback: bool,
    /// When it was last sent.
    pub sent_at: jiff::Timestamp,
    /// The last sign the daemon is on it: the send, or a `run_preparing`.
    pub heard_at: jiff::Timestamp,
    pub state: OutgoingState,
    /// What the daemon said it waits on, the latest first.
    #[serde(skip)]
    pub stage: Option<Open<RunPreparingStage>>,
}

/// Where a message is.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum OutgoingState {
    /// The session it starts is being created.
    Creating,
    /// Sent; no answer yet.
    Sending,
    /// There was no connection: it goes out when the client reconnects.
    Offline,
    /// The daemon took it; its record is on the way.
    Answered,
    /// Not sent, or not known to be: the user retries, edits, or discards.
    Failed { reason: String },
}

/// What a client shows of a message, from its state and age.
#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Creating {
        elapsed: Duration,
    },
    /// Just sent.
    Sending {
        elapsed: Duration,
    },
    /// Past [`WAITING_AFTER`] with nothing heard.
    Waiting {
        elapsed: Duration,
    },
    /// Past [`SLOW_AFTER`] with nothing heard.
    Slow {
        elapsed: Duration,
    },
    /// The daemon said what it waits on.
    Preparing {
        stage: Open<RunPreparingStage>,
        elapsed: Duration,
    },
    Offline,
    Failed {
        reason: String,
    },
}

impl Phase {
    /// Whether the user has to act on it.
    #[must_use]
    pub fn unsent(&self) -> bool {
        matches!(self, Self::Offline | Self::Failed { .. })
    }
}

/// How a session's record of a key stands: see [`SessionState::input_keys`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputKey {
    /// A run started under the key; its input is not recorded yet.
    Started(RunId),
    /// The input is recorded: submitted, admitted, or queued.
    Recorded,
    /// The run the key started ended before it recorded the input.
    Ended,
}

/// Records what `payload` says of input keys into `keys`.
pub(crate) fn note_input_key(
    keys: &mut HashMap<ClientRunId, InputKey>,
    run_id: Option<RunId>,
    payload: &cookie_agent_protocol::EventPayload,
) {
    use cookie_agent_protocol::EventPayload;
    match payload {
        EventPayload::RunStarted { client_run_id, .. } => {
            if let Some(run_id) = run_id {
                keys.entry(client_run_id.clone())
                    .or_insert(InputKey::Started(run_id));
            }
        }
        EventPayload::UserInputSubmitted {
            client_input_id: Some(key),
            ..
        }
        | EventPayload::UserInputAdmitted {
            client_input_id: Some(key),
            ..
        }
        | EventPayload::UserInputQueued {
            client_run_id: key, ..
        } => {
            keys.insert(key.clone(), InputKey::Recorded);
        }
        // A run's input recorded without a key (a daemon older than client
        // protocol 4.1.0) still took the input its key started it with.
        EventPayload::UserInputSubmitted {
            client_input_id: None,
            ..
        } => {
            if let Some(run_id) = run_id {
                for key in keys.values_mut() {
                    if *key == InputKey::Started(run_id) {
                        *key = InputKey::Recorded;
                    }
                }
            }
        }
        EventPayload::RunFinished { .. } => {
            if let Some(run_id) = run_id {
                for key in keys.values_mut() {
                    if *key == InputKey::Started(run_id) {
                        *key = InputKey::Ended;
                    }
                }
            }
        }
        _ => {}
    }
}

/// A message to add to the outbox: what [`Outgoing`] holds before it is
/// sent.
#[derive(Clone, Debug)]
pub struct Message {
    pub key: ClientRunId,
    /// `None` while its session is still to be created.
    pub session: Option<SessionId>,
    pub content: UserContent,
    pub input: ComposerInput,
    pub mode: InputDelivery,
    pub selection: Option<RunSelection>,
    pub reset_fallback: bool,
}

/// The messages this client has on their way, in the order they were sent.
#[derive(Clone, Debug, Default)]
pub struct Outbox {
    entries: Vec<Outgoing>,
    /// Changes with every change, for views that cache what they draw.
    version: u64,
}

impl Outbox {
    #[must_use]
    pub fn version(&self) -> u64 {
        self.version
    }

    fn changed(&mut self) {
        self.version = self.version.wrapping_add(1);
    }

    /// Adds a message about to be sent: `Sending`, or `Creating` when its
    /// session does not exist yet.
    pub fn push(&mut self, message: Message) {
        let Message {
            key,
            session,
            content,
            input,
            mode,
            selection,
            reset_fallback,
        } = message;
        let now = jiff::Timestamp::now();
        self.entries.retain(|entry| entry.key != key);
        self.entries.push(Outgoing {
            state: if session.is_some() {
                OutgoingState::Sending
            } else {
                OutgoingState::Creating
            },
            key,
            session,
            content,
            input,
            mode,
            selection,
            reset_fallback,
            sent_at: now,
            heard_at: now,
            stage: None,
        });
        self.changed();
    }

    /// Puts back messages a reload kept. Each is sent again with its key.
    pub fn restore(&mut self, entries: impl IntoIterator<Item = Outgoing>) {
        for entry in entries {
            if !self.entries.iter().any(|held| held.key == entry.key) {
                self.entries.push(entry);
            }
        }
        self.changed();
    }

    #[must_use]
    pub fn entries(&self) -> &[Outgoing] {
        &self.entries
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub fn get(&self, key: &ClientRunId) -> Option<&Outgoing> {
        self.entries.iter().find(|entry| &entry.key == key)
    }

    /// `session`'s messages, oldest first.
    pub fn for_session(&self, session: SessionId) -> impl Iterator<Item = &Outgoing> {
        self.entries
            .iter()
            .filter(move |entry| entry.session == Some(session))
    }

    /// Whether `session` has a message on its way or waiting on the user.
    #[must_use]
    pub fn holds(&self, session: SessionId) -> bool {
        self.for_session(session).next().is_some()
    }

    /// How many of `session`'s messages wait on the user.
    #[must_use]
    pub fn unsent(&self, session: SessionId) -> usize {
        self.for_session(session)
            .filter(|entry| {
                matches!(
                    entry.state,
                    OutgoingState::Offline | OutgoingState::Failed { .. }
                )
            })
            .count()
    }

    /// Whether `session` has a message starting a run that the daemon is
    /// still on: the client counts the session as busy meanwhile.
    #[must_use]
    pub fn starting(&self, session: SessionId) -> bool {
        self.for_session(session).any(|entry| {
            matches!(
                entry.state,
                OutgoingState::Creating | OutgoingState::Sending | OutgoingState::Answered
            )
        })
    }

    /// Takes a message out: the user edits or discards it.
    pub fn remove(&mut self, key: &ClientRunId) -> Option<Outgoing> {
        let position = self.entries.iter().position(|entry| &entry.key == key)?;
        self.changed();
        Some(self.entries.remove(position))
    }

    fn entry_mut(&mut self, key: &ClientRunId) -> Option<&mut Outgoing> {
        self.version = self.version.wrapping_add(1);
        self.entries.iter_mut().find(|entry| &entry.key == key)
    }

    /// The session a `Creating` message starts now exists.
    pub fn created(&mut self, key: &ClientRunId, session: SessionId) {
        if let Some(entry) = self.entry_mut(key) {
            entry.session = Some(session);
            entry.state = OutgoingState::Sending;
            entry.heard_at = jiff::Timestamp::now();
        }
    }

    /// Marks a message sent again and returns what to send: the same key,
    /// so a daemon that took it the first time answers with what it did.
    pub fn resend(&mut self, key: &ClientRunId) -> Option<SessionSubmitInputParams> {
        let entry = self.entry_mut(key)?;
        let session = entry.session?;
        let content = entry.content.clone();
        let now = jiff::Timestamp::now();
        entry.state = OutgoingState::Sending;
        entry.sent_at = now;
        entry.heard_at = now;
        entry.stage = None;
        Some(SessionSubmitInputParams {
            session,
            content,
            mode: entry.mode,
            selection: entry.selection.clone(),
            client_run_id: entry.key.clone(),
            reset_fallback: entry.reset_fallback,
        })
    }

    /// What to send for a message, without changing it.
    #[must_use]
    pub fn params(&self, key: &ClientRunId) -> Option<SessionSubmitInputParams> {
        let entry = self.get(key)?;
        Some(SessionSubmitInputParams {
            session: entry.session?,
            content: entry.content.clone(),
            mode: entry.mode,
            selection: entry.selection.clone(),
            client_run_id: entry.key.clone(),
            reset_fallback: entry.reset_fallback,
        })
    }

    /// The daemon answered. A plugin that handled the message leaves
    /// nothing to wait for; anything else waits for its record.
    pub fn answered(&mut self, key: &ClientRunId, result: &SessionSubmitInputResult) {
        if matches!(result, SessionSubmitInputResult::Handled { .. }) {
            self.remove(key);
        } else if let Some(entry) = self.entry_mut(key) {
            entry.state = OutgoingState::Answered;
            entry.heard_at = jiff::Timestamp::now();
        }
    }

    /// The message was not sent: refused, or no answer came.
    pub fn failed(&mut self, key: &ClientRunId, reason: impl Into<String>) {
        if let Some(entry) = self.entry_mut(key) {
            entry.state = OutgoingState::Failed {
                reason: reason.into(),
            };
            entry.stage = None;
        }
    }

    /// There was no connection to send it on.
    pub fn offline(&mut self, key: &ClientRunId) {
        if let Some(entry) = self.entry_mut(key) {
            entry.state = OutgoingState::Offline;
            entry.stage = None;
        }
    }

    /// The keys of messages to send once the client is connected again:
    /// those sent while offline, and those whose answer the lost
    /// connection took with it.
    #[must_use]
    pub fn to_resend(&self) -> Vec<ClientRunId> {
        self.entries
            .iter()
            .filter(|entry| {
                entry.session.is_some()
                    && matches!(entry.state, OutgoingState::Offline | OutgoingState::Sending)
            })
            .map(|entry| entry.key.clone())
            .collect()
    }

    /// The daemon said what the run `key` asked for waits on.
    pub fn preparing(&mut self, key: &ClientRunId, stage: Open<RunPreparingStage>) {
        if let Some(entry) = self.entry_mut(key)
            && matches!(
                entry.state,
                OutgoingState::Sending | OutgoingState::Answered
            )
        {
            entry.stage = Some(stage);
            entry.heard_at = jiff::Timestamp::now();
        }
    }

    /// Whether [`Self::expire`] at `now` would change anything.
    #[must_use]
    pub fn due(&self, now: jiff::Timestamp) -> bool {
        self.entries.iter().any(|entry| {
            entry.state == OutgoingState::Sending && elapsed(entry.heard_at, now) >= SEND_DEADLINE
        })
    }

    /// Marks messages nothing was heard of for [`SEND_DEADLINE`] as not
    /// sent. Returns whether any changed.
    pub fn expire(&mut self, now: jiff::Timestamp) -> bool {
        let mut changed = false;
        for entry in &mut self.entries {
            if entry.state == OutgoingState::Sending
                && elapsed(entry.heard_at, now) >= SEND_DEADLINE
            {
                entry.state = OutgoingState::Failed {
                    reason: format!("the daemon didn't answer in {} s", SEND_DEADLINE.as_secs()),
                };
                entry.stage = None;
                changed = true;
            }
        }
        if changed {
            self.changed();
        }
        changed
    }

    /// Drops the messages their sessions recorded, and fails the ones whose
    /// run ended without taking them. A message the daemon took for a
    /// session this client no longer follows goes too: the session's log
    /// shows it when the session is opened. Returns whether any changed.
    pub fn settle(&mut self, sessions: &HashMap<SessionId, SessionState>) -> bool {
        let before = self.entries.len();
        let mut failed = false;
        self.entries.retain_mut(|entry| {
            let Some(session) = entry.session else {
                return true;
            };
            let Some(state) = sessions.get(&session) else {
                return entry.state != OutgoingState::Answered;
            };
            match state.input_keys.get(&entry.key) {
                Some(InputKey::Recorded) => false,
                Some(InputKey::Ended)
                    if matches!(
                        entry.state,
                        OutgoingState::Sending | OutgoingState::Answered
                    ) =>
                {
                    entry.state = OutgoingState::Failed {
                        reason: "its run ended before it took the message".to_owned(),
                    };
                    entry.stage = None;
                    failed = true;
                    true
                }
                _ => true,
            }
        });
        let changed = failed || self.entries.len() != before;
        if changed {
            self.changed();
        }
        changed
    }
}

impl Outgoing {
    /// What to show of it at `now`.
    #[must_use]
    pub fn phase(&self, now: jiff::Timestamp) -> Phase {
        let elapsed = elapsed(self.sent_at, now);
        match &self.state {
            OutgoingState::Creating => Phase::Creating { elapsed },
            OutgoingState::Offline => Phase::Offline,
            OutgoingState::Failed { reason } => Phase::Failed {
                reason: reason.clone(),
            },
            OutgoingState::Sending | OutgoingState::Answered => match &self.stage {
                Some(stage) => Phase::Preparing {
                    stage: stage.clone(),
                    elapsed,
                },
                None if elapsed < WAITING_AFTER => Phase::Sending { elapsed },
                None if elapsed < SLOW_AFTER => Phase::Waiting { elapsed },
                None => Phase::Slow { elapsed },
            },
        }
    }

    /// The message's text as it shows: what the composer held, or the
    /// content's text for a message the composer did not write.
    #[must_use]
    pub fn text(&self) -> String {
        if self.input.text.is_empty() && self.input.files.is_empty() {
            self.content.as_plain_text().into_owned()
        } else {
            self.input.text.clone()
        }
    }
}

/// What a `run_preparing` stage says, as a short phrase without a trailing
/// ellipsis: "starting runtime box".
#[must_use]
pub fn stage_label(stage: &Open<RunPreparingStage>) -> String {
    match stage {
        Open::Known(RunPreparingStage::WaitingForSession {}) => {
            "waiting for the session to be free".to_owned()
        }
        Open::Known(RunPreparingStage::StartingRuntime { runtime }) => {
            format!("starting runtime {runtime}")
        }
        Open::Known(RunPreparingStage::ConnectingMcp {}) => "connecting MCP servers".to_owned(),
        Open::Known(RunPreparingStage::RunningPlugins {}) => "waiting for plugins".to_owned(),
        Open::Known(RunPreparingStage::ReadingInstructions {}) => "reading AGENTS.md".to_owned(),
        Open::Unknown { .. } => "preparing the run".to_owned(),
    }
}

fn elapsed(since: jiff::Timestamp, now: jiff::Timestamp) -> Duration {
    now.duration_since(since)
        .try_into()
        .unwrap_or(Duration::ZERO)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use cookie_agent_protocol::{
        ClientRunId, EventPayload, InputDelivery, Open, RunId, RunPreparingStage, SessionId,
        SessionSubmitInputResult,
    };

    use super::{InputKey, Message, Outbox, OutgoingState, Phase, SEND_DEADLINE, note_input_key};
    use crate::{ComposerInput, SessionState};

    fn key(name: &str) -> ClientRunId {
        ClientRunId::new(name).unwrap()
    }

    fn outbox_with(session: SessionId, name: &str) -> Outbox {
        let mut outbox = Outbox::default();
        outbox.push(Message {
            key: key(name),
            session: Some(session),
            content: "hello".into(),
            input: ComposerInput::text("hello"),
            mode: InputDelivery::Steer,
            selection: None,
            reset_fallback: false,
        });
        outbox
    }

    fn sessions_with(
        session: SessionId,
        keys: &[(&str, InputKey)],
    ) -> HashMap<SessionId, SessionState> {
        let mut state = SessionState::default();
        for (name, value) in keys {
            state.input_keys.insert(key(name), *value);
        }
        HashMap::from([(session, state)])
    }

    #[test]
    fn a_message_goes_once_its_session_records_it() {
        let session = SessionId::new_v7();
        let mut outbox = outbox_with(session, "a");
        let run = RunId::new_v7();
        assert!(!outbox.settle(&sessions_with(session, &[("a", InputKey::Started(run))])));
        assert!(outbox.holds(session), "started, its input not recorded yet");
        assert!(outbox.settle(&sessions_with(session, &[("a", InputKey::Recorded)])));
        assert!(outbox.is_empty());
    }

    #[test]
    fn a_run_that_ends_without_the_message_leaves_it_unsent() {
        let session = SessionId::new_v7();
        let mut outbox = outbox_with(session, "a");
        outbox.settle(&sessions_with(session, &[("a", InputKey::Ended)]));
        assert!(matches!(
            outbox.get(&key("a")).unwrap().state,
            OutgoingState::Failed { .. }
        ));
        assert_eq!(outbox.unsent(session), 1);
    }

    #[test]
    fn input_keys_follow_the_records() {
        let mut keys = HashMap::new();
        let run = RunId::new_v7();
        let started = serde_json::from_value::<EventPayload>(serde_json::json!({
            "type": "user_input_submitted",
            "content": [{"type": "text", "text": "hi"}],
        }))
        .unwrap();
        note_input_key(
            &mut keys,
            Some(run),
            &EventPayload::RunFinished {
                outcome: Open::Known(cookie_agent_protocol::RunOutcome::completed(None)),
            },
        );
        assert!(keys.is_empty());
        keys.insert(key("a"), InputKey::Started(run));
        keys.insert(key("b"), InputKey::Started(RunId::new_v7()));
        // An older daemon's record names no key: the run's own key counts.
        note_input_key(&mut keys, Some(run), &started);
        assert_eq!(keys[&key("a")], InputKey::Recorded);
        note_input_key(
            &mut keys,
            Some(run),
            &EventPayload::RunFinished {
                outcome: Open::Known(cookie_agent_protocol::RunOutcome::completed(None)),
            },
        );
        assert!(matches!(keys[&key("b")], InputKey::Started(_)));
        note_input_key(
            &mut keys,
            Some(RunId::new_v7()),
            &EventPayload::UserInputAdmitted {
                content: "steer".into(),
                client_input_id: Some(key("c")),
            },
        );
        assert_eq!(keys[&key("c")], InputKey::Recorded);
    }

    #[test]
    fn a_resend_keeps_the_key_and_starts_the_clock_again() {
        let session = SessionId::new_v7();
        let mut outbox = outbox_with(session, "a");
        outbox.failed(&key("a"), "refused");
        let params = outbox.resend(&key("a")).unwrap();
        assert_eq!(params.client_run_id, key("a"));
        assert_eq!(outbox.get(&key("a")).unwrap().state, OutgoingState::Sending);
    }

    #[test]
    fn nothing_heard_until_the_deadline_reads_as_not_sent() {
        let session = SessionId::new_v7();
        let mut outbox = outbox_with(session, "a");
        let sent = outbox.get(&key("a")).unwrap().heard_at;
        let just_before = sent + (SEND_DEADLINE - std::time::Duration::from_millis(1));
        assert!(!outbox.expire(just_before));
        // A sign of the daemon preparing it moves the deadline.
        outbox.preparing(&key("a"), Open::Known(RunPreparingStage::ConnectingMcp {}));
        let heard = outbox.get(&key("a")).unwrap().heard_at;
        assert!(!outbox.expire(heard + (SEND_DEADLINE - std::time::Duration::from_millis(1))));
        assert!(outbox.expire(heard + SEND_DEADLINE));
        assert!(outbox.get(&key("a")).unwrap().phase(heard).unsent());
    }

    #[test]
    fn the_phase_follows_the_age_until_the_daemon_names_a_stage() {
        let session = SessionId::new_v7();
        let mut outbox = outbox_with(session, "a");
        let entry = outbox.get(&key("a")).unwrap().clone();
        let at = |millis: u64| entry.sent_at + std::time::Duration::from_millis(millis);
        assert!(matches!(entry.phase(at(0)), Phase::Sending { .. }));
        assert!(matches!(entry.phase(at(1499)), Phase::Sending { .. }));
        assert!(matches!(entry.phase(at(1500)), Phase::Waiting { .. }));
        assert!(matches!(entry.phase(at(10_000)), Phase::Slow { .. }));
        outbox.preparing(
            &key("a"),
            Open::Known(RunPreparingStage::ReadingInstructions {}),
        );
        assert!(matches!(
            outbox.get(&key("a")).unwrap().phase(at(10_000)),
            Phase::Preparing { .. }
        ));
    }

    #[test]
    fn a_handled_message_leaves_nothing_to_wait_for() {
        let session = SessionId::new_v7();
        let mut outbox = outbox_with(session, "a");
        outbox.answered(
            &key("a"),
            &SessionSubmitInputResult::Handled {
                reason: "plugin".into(),
            },
        );
        assert!(outbox.is_empty());
    }

    #[test]
    fn an_answered_message_of_a_session_no_longer_followed_goes() {
        let session = SessionId::new_v7();
        let mut outbox = outbox_with(session, "a");
        outbox.answered(
            &key("a"),
            &SessionSubmitInputResult::Started {
                run_id: RunId::new_v7(),
            },
        );
        assert!(outbox.settle(&HashMap::new()));
        assert!(outbox.is_empty());
        // One still waiting on the user stays.
        let mut outbox = outbox_with(session, "b");
        outbox.failed(&key("b"), "refused");
        assert!(!outbox.settle(&HashMap::new()));
        assert_eq!(outbox.unsent(session), 1);
    }
}
