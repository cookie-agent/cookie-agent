//! Work an ACP agent starts on its own (`docs/site/specs/acp-v2.md`
//! sections 6 and 7), such as Claude Code's follow-up after a background
//! command it started ends.
//!
//! Between runs a listener reads the session's updates and keeps them for
//! the next round. When the agent's foreground work starts with no run of
//! cookie's open (`state_update` `running` or `requires_action`, or a
//! request to answer), the session accepts a producer message from the
//! agent itself, owner `acp_agent`, and the run it starts listens: it sends
//! no prompt, takes what the listener kept, and ends at the work's `idle`.
//! A title applies at once: Codex's adapter names a session seconds after
//! its first turn ended, and there may be no next round to take it.

use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;

use cookie_agent_protocol::{
    AcpSessionUpdate, ProducerDeliveryMode, ProducerIdempotencyKey, ProducerMessageId,
    ProducerOwner, SafeDisplayText, SessionId, SessionStatus, UserContent,
};
use serde_json::Value;

use super::super::{Engine, EngineError, Event, event_origin};
use super::process::SessionEvent;
use super::runner::LiveSession;
use super::terminal::TerminalUpdate;

/// How long the listener waits for a wake's run to take the session's
/// updates before it listens again.
const WAKE_START_WAIT: Duration = Duration::from_secs(30);

/// How long a subagent's first work waits for its task: the adapter sends
/// the subagent's `running` first and its task right after.
const TASK_WAIT: Duration = Duration::from_secs(2);

/// The body of a wake's producer message: v2 names no cause.
const WAKE_BODY: &str = "The agent started work on its own.";

/// Whether `event` means the agent's foreground work started: its state
/// is `running` or `requires_action`, or it asks something to answer.
fn starts_work(event: &SessionEvent) -> bool {
    match event {
        SessionEvent::Update(update) => {
            update.get("sessionUpdate").and_then(Value::as_str) == Some("state_update")
                && matches!(
                    update.get("state").and_then(Value::as_str),
                    Some("running" | "requires_action")
                )
        }
        SessionEvent::Permission(..)
        | SessionEvent::BridgeCall { .. }
        | SessionEvent::Elicitation(..) => true,
    }
}

/// The most events a live session keeps between runs. An agent that goes on
/// reporting without starting any work must not grow this without end.
const MAX_CARRIED: usize = 4096;

/// Drops the oldest plain updates past `limit`. Those are only what the agent
/// reported meanwhile; a request waits for an answer, and a task the wake's
/// body, which is what `keep` says.
fn bound_carried(
    carried: &mut Vec<SessionEvent>,
    limit: usize,
    keep: impl Fn(&SessionEvent) -> bool,
) {
    while carried.len() > limit {
        let Some(oldest) = carried
            .iter()
            .position(|event| matches!(event, SessionEvent::Update(_)) && !keep(event))
        else {
            return;
        };
        carried.remove(oldest);
    }
}

/// The task a message to `live`'s session gave it among what the listener
/// kept, such as a subagent's prompt from its parent: the wake's body. It
/// is taken out of what the listener kept, so the run does not show it a
/// second time.
fn take_task(live: &LiveSession) -> Option<WakeTask> {
    let mut carried = live
        .carried
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (index, task) = carried
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, event)| wake_task(live, event).map(|task| (index, task)))?;
    carried.remove(index);
    Some(task)
}

/// A message that started a wake: its text, and the ACP session that sent
/// it, when it names one.
struct WakeTask {
    text: String,
    sender: Option<String>,
}

/// The task `event` gives `live`'s session: a message to it.
fn wake_task(live: &LiveSession, event: &SessionEvent) -> Option<WakeTask> {
    let SessionEvent::Update(update) = event else {
        return None;
    };
    if update.get("sessionUpdate").and_then(Value::as_str) != Some("session_message")
        || update.get("recipientSessionId").and_then(Value::as_str)
            != Some(live.acp_session_id.as_str())
    {
        return None;
    }
    let text = update
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(super::wire::content_text)
        .collect::<Vec<_>>()
        .join("\n");
    (!text.trim().is_empty()).then(|| WakeTask {
        text,
        sender: update
            .get("senderSessionId")
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

/// [`wake_task`]'s text.
fn task_text(live: &LiveSession, event: &SessionEvent) -> Option<String> {
    wake_task(live, event).map(|task| task.text)
}

impl Engine {
    /// Listens to `live`'s session between runs, until the session is no
    /// longer `live` or its process ends.
    pub(super) fn listen_between_runs(&self, live: &LiveSession) {
        let engine = self.clone();
        let live = live.clone();
        tokio::spawn(async move { engine.listen(live).await });
    }

    async fn listen(self, live: LiveSession) {
        let (rounds, round_taken) = &*Arc::clone(&live.rounds);
        loop {
            // A round is about to take the updates: stay off them.
            if live.waiting.load(Ordering::SeqCst) > 0 {
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_millis(5)) => {}
                    () = live.process.exited.cancelled() => return,
                }
                continue;
            }
            let mut events = tokio::select! {
                events = live.events.lock() => events,
                () = live.process.exited.cancelled() => {
                    self.acp_commands_gone(live.session);
                    return;
                }
            };
            if live.waiting.load(Ordering::SeqCst) > 0 {
                continue;
            }
            let event = tokio::select! {
                biased;
                // A round wants the updates: it takes the lock next.
                () = live.wanted.notified() => {
                    drop(events);
                    tokio::task::yield_now().await;
                    continue;
                }
                event = events.recv() => event,
            };
            let Some(event) = event else {
                if live.process.exited.is_cancelled() {
                    self.acp_commands_gone(live.session);
                }
                return;
            };
            // Work starts: what already came with it too, such as the task a
            // subagent got, which follows its `running`.
            let mut batch = vec![event];
            if starts_work(&batch[0]) {
                while let Ok(more) = events.try_recv() {
                    batch.push(more);
                }
                // A subagent's first work starts before its task arrives;
                // waiting for it lets the run start with the task.
                let has_task = |batch: &[SessionEvent]| {
                    batch
                        .iter()
                        .chain(
                            live.carried
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                .iter(),
                        )
                        .any(|event| task_text(&live, event).is_some())
                };
                if !has_task(&batch) && self.awaits_first_task(live.session) {
                    let deadline = tokio::time::Instant::now() + TASK_WAIT;
                    while let Ok(Some(more)) =
                        tokio::time::timeout_at(deadline, events.recv()).await
                    {
                        let task = task_text(&live, &more).is_some();
                        batch.push(more);
                        if task {
                            break;
                        }
                    }
                }
            }
            drop(events);
            if !self.still_live(&live) {
                return;
            }
            let mut wakes = false;
            for event in batch {
                // A command running in the background ended: the session
                // shows it before the run it may wake. The run that takes
                // the update finds the command already gone.
                if let SessionEvent::Update(update) = &event
                    && update.get("sessionUpdate").and_then(Value::as_str)
                        == Some("terminal_update")
                    && let Some(read) = TerminalUpdate::read("terminal_update", update)
                    && let Some(exit) = read.exit
                    && let Some(ended) = self.acp_terminal_exited(live.session, &read.id, exit)
                {
                    let _ = self
                        .append(
                            live.session,
                            None,
                            event_origin("engine:acp"),
                            Event::AcpSessionUpdated {
                                update: AcpSessionUpdate {
                                    background_ended: Some(ended),
                                    ..AcpSessionUpdate::default()
                                },
                            },
                        )
                        .await;
                }
                // A subagent announced between runs gets its session at
                // once, so its own work shows while this session is idle.
                if let SessionEvent::Update(update) = &event
                    && update.get("sessionUpdate").and_then(Value::as_str)
                        == Some("subagent_update")
                {
                    self.acp_subagent_update(&live, None, update).await;
                    continue;
                }
                // The agent named the session after its run ended. A session
                // with no run yet keeps the title for its first.
                if let SessionEvent::Update(update) = &event
                    && update.get("sessionUpdate").and_then(Value::as_str)
                        == Some("session_info_update")
                    && let Some(title) = update.get("title").and_then(Value::as_str)
                    && let Some((_, run, _)) = self
                        .inner
                        .store
                        .get(live.session)
                        .ok()
                        .and_then(|projection| projection.log.last_run_started())
                {
                    let _ = self
                        .set_acp_title(live.session, &live.agent.id, run, title)
                        .await;
                    continue;
                }
                wakes |= starts_work(&event);
                let mut carried = live
                    .carried
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                carried.push(event);
                bound_carried(&mut carried, MAX_CARRIED, |event| {
                    task_text(&live, event).is_some()
                });
            }
            if !wakes {
                continue;
            }
            // Listen again once the wake's run took the updates; its round
            // holds them until the work ends.
            let before = rounds.load(Ordering::SeqCst);
            let taken = round_taken.notified();
            tokio::pin!(taken);
            taken.as_mut().enable();
            let task = take_task(&live);
            if self.start_acp_wake(live.clone(), task).await.is_err() {
                continue;
            }
            if rounds.load(Ordering::SeqCst) == before {
                tokio::select! {
                    () = taken => {}
                    () = tokio::time::sleep(WAKE_START_WAIT) => {}
                    () = live.process.exited.cancelled() => return,
                }
            }
        }
    }

    /// Whether `session` is an ACP agent's subagent that has not run yet,
    /// whose first work comes with a task.
    fn awaits_first_task(&self, session: SessionId) -> bool {
        self.inner.store.get(session).is_ok_and(|projection| {
            projection.log.last_run_started().is_none() && projection.log.is_acp_subagent()
        })
    }

    /// Whether `live` is still its cookie session's ACP session.
    fn still_live(&self, live: &LiveSession) -> bool {
        self.live_session(live.session).is_some_and(|known| {
            Arc::ptr_eq(&known.process, &live.process)
                && known.acp_session_id == live.acp_session_id
        })
    }

    /// Records that the agent of `live` started work on its
    /// own, which starts a run to show it; nothing when a run is already
    /// open, which takes the work in.
    async fn start_acp_wake(
        &self,
        live: LiveSession,
        task: Option<WakeTask>,
    ) -> Result<(), EngineError> {
        let session = live.session;
        self.on_actor(session, move |engine| {
            if live.process.exited.is_cancelled() || !engine.still_live(&live) {
                return Ok(());
            }
            let running = engine
                .inner
                .sessions
                .active
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .values()
                .any(|run| run.session == session)
                || engine.inner.store.get(session)?.status == SessionStatus::Running;
            if running {
                return Ok(());
            }
            // A task comes from the session's parent, which its label
            // names, unless one of the agent's own subagents sent it.
            let child = task
                .as_ref()
                .and_then(|task| task.sender.as_deref())
                .and_then(|sender| super::lock(&live.process.subagents).get(sender).copied());
            let description = match (&task, child) {
                (Some(_), Some(child)) => {
                    let name = engine.acp_session_label(child);
                    format!(
                        "{}{}",
                        cookie_agent_protocol::AGENT_MESSAGE_DESCRIPTION_PREFIX,
                        cookie_agent_protocol::message_source(
                            cookie_agent_protocol::MessageSource::Child,
                            name.as_deref(),
                            child,
                        )
                    )
                }
                (Some(_), None) => match engine.inner.store.get(session)?.meta.origin {
                    cookie_agent_protocol::SessionOrigin::Delegated {
                        parent_session_id, ..
                    } => {
                        let parent = engine.acp_parent_short_id(session);
                        format!(
                            "{}{}",
                            cookie_agent_protocol::AGENT_MESSAGE_DESCRIPTION_PREFIX,
                            cookie_agent_protocol::message_source(
                                cookie_agent_protocol::MessageSource::Parent,
                                parent.as_deref(),
                                parent_session_id,
                            )
                        )
                    }
                    // A root session has no parent: the sender is a session
                    // the daemon cannot name, such as a subagent the agent
                    // started before a restart.
                    cookie_agent_protocol::SessionOrigin::Root => format!(
                        "{}another agent session",
                        cookie_agent_protocol::AGENT_MESSAGE_DESCRIPTION_PREFIX
                    ),
                },
                (None, _) => "Woke on its own".to_owned(),
            };
            engine.append_direct(
                session,
                None,
                event_origin("engine:acp"),
                Event::ProducerMessageAccepted {
                    message_id: ProducerMessageId::new_v7(),
                    producer_owner: ProducerOwner::AcpAgent {
                        agent: live.agent.id,
                        sender: child,
                    },
                    mode: ProducerDeliveryMode::Steer,
                    idempotency_key: ProducerIdempotencyKey::new(
                        ProducerMessageId::new_v7().to_string(),
                    )
                    .expect("UUID idempotency key"),
                    description: SafeDisplayText::new(
                        description
                            .chars()
                            .take(SafeDisplayText::MAX_BYTES / 4)
                            .collect::<String>(),
                    )
                    .expect("control-free bounded description"),
                    body: UserContent::text(
                        task.as_ref().map_or(WAKE_BODY, |task| task.text.as_str()),
                    ),
                    reminder: None,
                    agent_hop: None,
                    retained_output: None,
                },
            )?;
            engine.inner.store.persist_buffered_session(session)?;
            Ok(())
        })
        .await
    }

    /// Drops what waits in `session`, when it is the ACP agent's own
    /// subagent, from anyone but the agent: cookie cannot prompt such a
    /// subagent, so a background result, a report, or a delivery could only
    /// fail its runs, and a failed run would leave it waiting for the next.
    /// Each one dropped is noted in the session. A message a claim holds
    /// stays; its run releases it first. Called on the session's actor.
    pub(in crate::runtime) fn drop_acp_subagent_mail_direct(
        &self,
        session: SessionId,
    ) -> Result<(), EngineError> {
        let projection = self.inner.store.get(session)?;
        if !projection.log.is_acp_subagent() {
            return Ok(());
        }
        let agent = projection.meta.creation_selection.agent.clone();
        let producers = self.goal_producer_projection(session)?;
        let mut dropped = false;
        for message in producers.messages.iter().filter(|message| {
            crate::runtime::messaging::producers::pending(message)
                && message.claims.is_empty()
                && !matches!(message.producer_owner, ProducerOwner::AcpAgent { .. })
        }) {
            self.append_direct(
                session,
                None,
                event_origin("engine:acp"),
                Event::ProducerMessageDiscarded {
                    message_id: message.message_id,
                    reminder: message.reminder,
                    producer_owner: message.producer_owner.clone(),
                },
            )?;
            self.append_direct(
                session,
                None,
                event_origin("engine:acp"),
                Event::Diagnostic {
                    source: cookie_agent_protocol::DiagnosticSource::engine("acp")
                        .expect("static diagnostic source is valid"),
                    kind: cookie_agent_protocol::DiagnosticKind::new("acp_agent")
                        .expect("static diagnostic kind is valid"),
                    message: format!(
                        "Dropped \"{}\": this is `{agent}`'s own subagent, which cookie cannot \
                         prompt.",
                        message.description.as_str()
                    ),
                    count: None,
                    detail: None,
                },
            )?;
            dropped = true;
        }
        if dropped {
            self.inner.store.persist_buffered_session(session)?;
        }
        Ok(())
    }

    /// Drops the agent's wakes waiting in `session` that a run took and
    /// failed: a wake shows work the agent was doing, and a run that failed
    /// to show it would fail again, started at once each time it ends. Work
    /// the agent starts later brings a wake of its own. Called on the
    /// session's actor.
    pub(in crate::runtime) fn drop_failed_acp_wakes_direct(
        &self,
        session: SessionId,
    ) -> Result<(), EngineError> {
        let projection = self.inner.store.get(session)?;
        let producers = self.goal_producer_projection(session)?;
        let mut dropped = false;
        for message in producers.messages.iter().filter(|message| {
            crate::runtime::messaging::producers::pending(message)
                && message.claims.is_empty()
                && matches!(message.producer_owner, ProducerOwner::AcpAgent { .. })
        }) {
            let Some((run, _)) = message.admission else {
                continue;
            };
            let failed = projection
                .run_outcome(run)
                .ok()
                .flatten()
                .is_some_and(|outcome| outcome.status == SessionStatus::Failed);
            if !failed {
                continue;
            }
            self.append_direct(
                session,
                None,
                event_origin("engine:acp"),
                Event::ProducerMessageDiscarded {
                    message_id: message.message_id,
                    reminder: None,
                    producer_owner: message.producer_owner.clone(),
                },
            )?;
            dropped = true;
        }
        if dropped {
            self.inner.store.persist_buffered_session(session)?;
        }
        Ok(())
    }

    /// Drops the agent's wakes still waiting when a run of `session` is
    /// stopped: the stop ended that work, so no run starts again to show
    /// it. A wake a claim holds stays; the run releases it first.
    pub(super) async fn drop_stopped_acp_wakes(
        &self,
        session: SessionId,
    ) -> Result<(), EngineError> {
        self.on_actor(session, move |engine| {
            engine.discard_acp_wakes(session, false)
        })
        .await
    }

    /// A wake is a request to listen to work in the agent process, not a
    /// prompt. Once that process is gone it must not bypass a restart hold.
    pub(in crate::runtime) fn discard_acp_wakes(
        &self,
        session: SessionId,
        recovery: bool,
    ) -> Result<(), EngineError> {
        let projection = self.goal_producer_projection(session)?;
        let mut dropped = false;
        for message in projection.messages.iter().filter(|message| {
            crate::runtime::messaging::producers::pending(message)
                && message.claims.is_empty()
                && matches!(message.producer_owner, ProducerOwner::AcpAgent { .. })
        }) {
            let event = Event::ProducerMessageDiscarded {
                message_id: message.message_id,
                reminder: None,
                producer_owner: message.producer_owner.clone(),
            };
            if recovery {
                self.append_recovery_direct(session, None, event_origin("engine:acp"), event)?;
            } else {
                self.append_direct(session, None, event_origin("engine:acp"), event)?;
            }
            dropped = true;
        }
        if dropped {
            self.inner.store.persist_buffered_session(session)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod carried_tests {
    use serde_json::json;

    use super::{SessionEvent, bound_carried};

    fn update(number: u64) -> SessionEvent {
        SessionEvent::Update(json!({ "number": number }))
    }

    fn numbers(carried: &[SessionEvent]) -> Vec<u64> {
        carried
            .iter()
            .filter_map(|event| match event {
                SessionEvent::Update(update) => update["number"].as_u64(),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_oldest_updates_go_past_the_limit() {
        let mut carried = (0..5).map(update).collect();
        bound_carried(&mut carried, 3, |_| false);
        assert_eq!(numbers(&carried), [2, 3, 4]);
    }

    #[test]
    fn nothing_goes_within_the_limit() {
        let mut carried = (0..3).map(update).collect();
        bound_carried(&mut carried, 3, |_| false);
        assert_eq!(numbers(&carried), [0, 1, 2]);
    }

    #[test]
    fn what_must_stay_stays_over_the_limit() {
        let mut carried = (0..4).map(update).collect();
        let task = |event: &SessionEvent| matches!(event, SessionEvent::Update(update) if update["number"] == 0);
        bound_carried(&mut carried, 2, task);
        assert_eq!(numbers(&carried), [0, 3]);
        let mut carried = (0..4).map(update).collect();
        bound_carried(&mut carried, 2, |_| true);
        assert_eq!(numbers(&carried), [0, 1, 2, 3]);
    }
}
