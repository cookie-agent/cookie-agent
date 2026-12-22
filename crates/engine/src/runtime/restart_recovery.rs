//! Restart recovery (`docs/site/specs/restart-recovery.md`): a run a daemon
//! restart ended, by a crash or by a clean shutdown, holds its root session
//! with `HeldReason::Restarted` and leaves the agent a restart notice; the
//! user's queued input waits with it; and a scan at startup repairs, and may
//! resume, the sessions a restart cut off.

use std::collections::{HashMap, HashSet};

use cookie_agent_protocol::{
    EventOrigin, EventPayload as Event, HeldReason, Open, ProducerDeliveryMode,
    ProducerIdempotencyKey, ProducerMessageId, ProducerOwner, RestartHow, RunId, SessionId,
    SessionOrigin, SessionStatus, ToolBackgroundState, ToolCallId, UserContent,
};

use super::{Engine, EngineError, event_origin, messaging::producers::producer_description};
use crate::goal_projection::pending;

/// The most background calls, and the most subagents, a notice names; the
/// rest it counts (D5).
const NOTICE_LIST_LIMIT: usize = 10;

/// The origin of what the startup scan does.
const SCAN_ORIGIN: &str = "engine:restart-recovery";

/// A background call a restart ended: its tool, what it ran, and its job.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct KilledCall {
    pub(crate) tool: String,
    pub(crate) what: String,
    pub(crate) job: String,
}

/// A subagent a restart cut off: its title and its handle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct KilledSubagent {
    pub(crate) title: String,
    pub(crate) handle: String,
}

/// What a restart notice says (`docs/site/specs/restart-recovery.md`
/// section 4).
#[derive(Clone, Debug)]
pub(crate) struct RestartNotice {
    pub(crate) at: jiff::Timestamp,
    pub(crate) how: RestartHow,
    waiting: bool,
    pub(crate) background_calls: Vec<KilledCall>,
    pub(crate) subagents: Vec<KilledSubagent>,
    /// The session's agent is an ACP agent, whose own process died too.
    pub(crate) acp: bool,
}

impl RestartNotice {
    /// What the restart ended, after the notice's description: ` · 2
    /// background calls, 1 subagent ended`, or nothing when it ended
    /// neither.
    pub(crate) fn ended(&self) -> String {
        let count = |count: usize, one: &str, many: &str| {
            (count > 0).then(|| format!("{count} {}", if count == 1 { one } else { many }))
        };
        let parts = [
            count(
                self.background_calls.len(),
                "background call",
                "background calls",
            ),
            count(self.subagents.len(), "subagent", "subagents"),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        if parts.is_empty() {
            String::new()
        } else {
            format!(" · {} ended", parts.join(", "))
        }
    }

    /// The notice's body, for the model.
    pub(crate) fn body(&self) -> String {
        let how = match self.how {
            RestartHow::Crash => "crash",
            RestartHow::Shutdown => "shutdown",
            RestartHow::Unknown => "unknown",
        };
        let mut body = format!(
            "<daemon_restarted at=\"{}\" how=\"{how}\">\n",
            self.at.strftime("%Y-%m-%dT%H:%M:%SZ")
        );
        body.push_str(match self.how {
            _ if self.waiting => {
                "The cookie daemon restarted while you were waiting for background work.\n"
            }
            RestartHow::Shutdown => {
                "The cookie daemon restarted while you were working, and your last turn was \
                 cut off; its unfinished tool calls were interrupted.\n"
            }
            _ => {
                "The cookie daemon restarted while you were working, and your last turn was \
                 cut off; its unfinished tool calls returned `restart_interrupted`.\n"
            }
        });
        let ended = !self.background_calls.is_empty() || !self.subagents.is_empty();
        if ended {
            body.push_str("The restart also ended:\n");
            if !self.background_calls.is_empty() {
                let names = self
                    .background_calls
                    .iter()
                    .map(|call| format!("{} `{}` (job {})", call.tool, call.what, call.job));
                body.push_str("- background calls: ");
                body.push_str(&bounded_list(names, self.background_calls.len()));
                body.push('\n');
            }
            if !self.subagents.is_empty() {
                let names = self
                    .subagents
                    .iter()
                    .map(|subagent| format!("\"{}\" ({})", subagent.title, subagent.handle));
                body.push_str("- subagents: ");
                body.push_str(&bounded_list(names, self.subagents.len()));
                body.push('\n');
            }
        }
        if self.acp {
            body.push_str(
                "Your own process restarted too: shells, tasks, and subagents you ran yourself \
                 were stopped.\n",
            );
        }
        // Where commands run in systemd scopes, what they detached outlives
        // the restart (`docs/site/specs/job-scopes.md`).
        if !self.background_calls.is_empty() || self.acp {
            body.push_str(
                "Commands they detached with `setsid` may still be running; look before you \
                 start one again.\n",
            );
        }
        if ended || self.acp {
            body.push_str("Check what they left before you go on.\n");
        } else {
            body.push_str("Check where you left off before you go on.\n");
        }
        body.push_str("</daemon_restarted>");
        body
    }
}

/// `items`, joined, the first [`NOTICE_LIST_LIMIT`] of `count` named and
/// the rest counted.
fn bounded_list(items: impl Iterator<Item = String>, count: usize) -> String {
    let mut text = items.take(NOTICE_LIST_LIMIT).collect::<Vec<_>>().join(", ");
    if count > NOTICE_LIST_LIMIT {
        text.push_str(&format!(", and {} more", count - NOTICE_LIST_LIMIT));
    }
    text
}

/// The first line of `text`, trimmed, or `fallback` when it is empty.
fn first_line(text: &str, fallback: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or(fallback)
        .to_owned()
}

/// A turn that stopped, or a wait that ended between turns. A wait has its
/// own identity: a child can work even before the root has had a turn.
#[derive(Clone, Copy)]
enum RestartCut {
    Run(RunId),
    Wait(jiff::Timestamp),
}

#[derive(Default)]
pub(super) struct RestartWaiters {
    roots: HashSet<SessionId>,
    frozen: bool,
}

/// The idempotency key of `run`'s notice: one run gets one notice.
fn notice_key(run: RunId) -> ProducerIdempotencyKey {
    ProducerIdempotencyKey::new(format!("restart:{run}")).expect("a run ID is a valid key")
}

impl Engine {
    /// Holds `session` and leaves its agent the restart notice, when a daemon
    /// restart ended its run `run` `how` and it is a root: a subagent is not
    /// held and gets no notice, its parent's names it (D7). Recorded once
    /// per run. `recovery` appends as adoption's repair does.
    pub(super) fn hold_after_restart_direct(
        &self,
        session: SessionId,
        run: RunId,
        how: RestartHow,
        recovery: bool,
    ) -> Result<(), EngineError> {
        self.record_restart_hold(session, RestartCut::Run(run), how, recovery)
    }

    fn record_restart_hold(
        &self,
        session: SessionId,
        cut: RestartCut,
        how: RestartHow,
        recovery: bool,
    ) -> Result<(), EngineError> {
        let projection = self.inner.store.get(session)?;
        if !matches!(projection.meta.origin, SessionOrigin::Root) {
            return Ok(());
        }
        let key = match cut {
            RestartCut::Run(run) => notice_key(run),
            RestartCut::Wait(since) => ProducerIdempotencyKey::new(format!("restart-wait:{since}"))
                .expect("a timestamp is a valid key"),
        };
        let owner = ProducerOwner::Restart {};
        if self
            .goal_producer_projection(session)?
            .accepted(&owner, &key)
            .is_some()
        {
            return Ok(());
        }
        let started = projection.log.state().latest_run_started().cloned();
        let since = match cut {
            RestartCut::Run(_) => started.as_ref().map(|event| event.timestamp),
            RestartCut::Wait(since) => Some(since),
        };
        let background_calls = self.killed_background_calls(session)?;
        // From placement and each child's `metadata`: only a child that may
        // have been cut off has its log read.
        let subagents = self
            .inner
            .store
            .children(session)
            .unwrap_or_default()
            .into_iter()
            .filter(|child| {
                matches!(
                    child.status,
                    SessionStatus::Running | SessionStatus::Interrupted | SessionStatus::Cancelled
                )
            })
            .filter_map(|child| self.cut_off_subagent(child.session_id, since, recovery))
            .collect::<Vec<_>>();
        let acp = started
            .and_then(|event| event.run_id)
            .and_then(|run| projection.runs.get(&run))
            .is_some_and(|ended| {
                projection
                    .log
                    .state()
                    .acp_agent(&ended.selection.agent)
                    .is_some()
            });
        let notice = RestartNotice {
            at: jiff::Timestamp::now(),
            how,
            waiting: matches!(cut, RestartCut::Wait(_)),
            background_calls,
            subagents,
            acp,
        };
        let append = |event: Event| {
            if recovery {
                self.append_recovery_direct(session, None, event_origin(SCAN_ORIGIN), event)
            } else {
                self.append_direct(session, None, event_origin(SCAN_ORIGIN), event)
            }
        };
        let reason = Open::Known(HeldReason::Restarted {
            how,
            background_calls: u32::try_from(notice.background_calls.len()).unwrap_or(u32::MAX),
            subagents: u32::try_from(notice.subagents.len()).unwrap_or(u32::MAX),
        });
        if projection.meta.held.as_ref() != Some(&reason) {
            append(Event::AutomaticRunsHeld { reason })?;
        }
        append(Event::ProducerMessageAccepted {
            message_id: ProducerMessageId::new_v7(),
            producer_owner: owner,
            mode: ProducerDeliveryMode::Queue,
            idempotency_key: key,
            description: producer_description(&format!("Daemon restarted{}", notice.ended()), ""),
            body: UserContent::text(notice.body()),
            reminder: None,
            agent_hop: None,
            retained_output: None,
        })?;
        self.inner.store.persist_buffered_session(session)?;
        Ok(())
    }

    /// Mirrors only the lost-on-restart kinds of wait. The caller serializes
    /// refreshes so an older transition cannot overwrite a newer one.
    pub(super) fn record_restart_wait(&self, session: SessionId, waits: bool) {
        let mut state = self
            .inner
            .restart_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if state.frozen
            || state.roots.contains(&session) == waits
            || !self.inner.store.is_owned(session)
        {
            return;
        }
        if waits && self.inner.store.parent_of(session).is_some() {
            return;
        }
        if let Err(error) =
            crate::blocking::off_worker(|| self.inner.store.set_restart_wait(session, waits))
        {
            eprintln!("session {session} restart wait not recorded: {error}");
            return;
        }
        if waits {
            state.roots.insert(session);
        } else {
            state.roots.remove(&session);
        }
    }

    pub(super) fn forget_restart_waits(&self, deleted: &HashSet<SessionId>) {
        self.inner
            .restart_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .roots
            .retain(|id| !deleted.contains(id));
    }

    /// Freeze before cancelling anything: a child ending or a background
    /// transport disconnecting during shutdown must not erase the wait.
    pub(super) fn freeze_restart_waits(&self) -> HashSet<SessionId> {
        let mut state = self
            .inner
            .restart_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        state.frozen = true;
        std::mem::take(&mut state.roots)
    }

    /// Repairs a waiting root without fabricating an interrupted turn. When
    /// the restart also ended a run, that run owns the single notice.
    pub(super) fn recover_root_after_restart(
        &self,
        session: SessionId,
        how: RestartHow,
        recovery: bool,
    ) -> Result<(), EngineError> {
        let projection = self.inner.store.get(session)?;
        if !matches!(projection.meta.origin, SessionOrigin::Root)
            || projection.status == SessionStatus::Running
        {
            return Ok(());
        }
        let wait = self.inner.store.restart_wait(session)?;
        let run_end = self.restart_hold_owed(session)?;
        if let Some((run, how, ended)) = run_end
            && wait.is_none_or(|since| ended >= since)
        {
            self.hold_after_restart_direct(session, run, how, recovery)?;
        } else if let Some(since) = wait
            && matches!(
                &projection.meta.held,
                None | Some(Open::Known(HeldReason::Restarted { .. }))
            )
        {
            self.record_restart_hold(session, RestartCut::Wait(since), how, recovery)?;
        }
        if wait.is_some() {
            self.inner.store.set_restart_wait(session, false)?;
        }
        Ok(())
    }

    /// The background calls a restart ended with `session`'s run, from its
    /// log: those that never reported, since the run after the restart
    /// before, which ended every call open then.
    fn killed_background_calls(&self, session: SessionId) -> Result<Vec<KilledCall>, EngineError> {
        let log = self.inner.store.log(session)?;
        let mut presentations = HashMap::<ToolCallId, (String, String)>::new();
        let mut open = Vec::<(ToolCallId, KilledCall)>::new();
        // A restart ended every call open at its run's end; the calls still
        // open at the latest such end are the ones this restart ended.
        let mut restarted = false;
        for event in log.history()? {
            let event = event?;
            match &event.payload {
                Event::ToolCallStarted { start } => {
                    let presentation = &start.presentation;
                    let what = presentation.primary_argument.as_ref().map_or_else(
                        || presentation.title.as_str().to_owned(),
                        |argument| argument.as_str().to_owned(),
                    );
                    presentations.insert(
                        start.tool_call_id,
                        (
                            presentation.tool.published_name.clone(),
                            first_line(&what, presentation.title.as_str()),
                        ),
                    );
                }
                Event::ToolCallTerminated { termination } => {
                    let started = presentations.remove(&termination.tool_call_id);
                    if let Some(result) = &termination.result
                        && let Some(background) = &result.background
                        && background.state == ToolBackgroundState::Job
                        && let Some(job) = &background.job
                    {
                        let (tool, what) = started.unwrap_or_else(|| {
                            ("tool".to_owned(), String::from("background call"))
                        });
                        open.push((
                            termination.tool_call_id,
                            KilledCall {
                                tool,
                                what,
                                job: job.clone(),
                            },
                        ));
                    }
                }
                Event::ProducerMessageAccepted {
                    producer_owner: ProducerOwner::Tool { tool_call_id },
                    ..
                } => open.retain(|(call, _)| call != tool_call_id),
                // Waiting roots have no interrupted run; their notice seals
                // the old set of jobs just as a restarted run does.
                Event::ProducerMessageAccepted {
                    producer_owner: ProducerOwner::Restart {},
                    ..
                } => open.clear(),
                Event::RunFinished { outcome }
                    if cookie_agent_protocol::restart_end(event.origin.as_ref(), outcome)
                        .is_some() =>
                {
                    restarted = true;
                }
                // A run after a restart: that restart's calls are over.
                Event::RunStarted { .. } if std::mem::take(&mut restarted) => open.clear(),
                _ => {}
            }
        }
        Ok(open.into_iter().map(|(_, call)| call).collect())
    }

    /// `child` as the notice names it, when the restart cut off its run: it
    /// is still running in its log, or its latest run ended by a restart
    /// since `since`, when its parent's run started.
    fn cut_off_subagent(
        &self,
        child: SessionId,
        since: Option<jiff::Timestamp>,
        adopting: bool,
    ) -> Option<KilledSubagent> {
        let projection = self.inner.store.get(child).ok()?;
        let cut = match projection.status {
            // Another session may already have woken the child on this daemon.
            SessionStatus::Running => !adopting || !self.inner.store.is_owned(child),
            SessionStatus::Interrupted | SessionStatus::Cancelled => {
                let ended = projection
                    .runs
                    .values()
                    .filter_map(|run| run.ended_seq)
                    .max()?;
                let event = projection
                    .log
                    .history_range(ended..=ended)
                    .ok()?
                    .next()?
                    .ok()?;
                std::iter::once(event).any(|event| {
                    since.is_none_or(|since| event.timestamp >= since)
                        && matches!(
                            &event.payload,
                            Event::RunFinished { outcome }
                                if cookie_agent_protocol::restart_end(
                                    event.origin.as_ref(),
                                    outcome,
                                )
                                .is_some()
                        )
                })
            }
            _ => false,
        };
        cut.then(|| KilledSubagent {
            title: projection
                .meta
                .title
                .as_ref()
                .map_or_else(|| "subagent".to_owned(), |title| title.as_str().to_owned()),
            handle: projection
                .meta
                .short_id
                .clone()
                .unwrap_or_else(|| child.to_string()),
        })
    }

    /// `session.queue.dismiss`: dismisses `message`, the session's waiting
    /// restart notice, so the next run goes without it. Whether it was
    /// waiting; any other message is refused, as only the notice can be
    /// dismissed (D6, D11).
    ///
    /// # Errors
    ///
    /// When the session is unknown, cannot take an append, or `message` is
    /// not a restart notice.
    pub async fn dismiss_queue_item(
        &self,
        session: SessionId,
        message: ProducerMessageId,
        origin: EventOrigin,
    ) -> Result<bool, EngineError> {
        self.ensure_appendable(session)?;
        self.ensure_session_owned(session)?;
        self.on_actor(session, move |engine| {
            let projection = engine.goal_producer_projection(session)?;
            let Some(found) = projection
                .messages
                .iter()
                .find(|record| record.message_id == message)
            else {
                return Ok(false);
            };
            if found.producer_owner != (ProducerOwner::Restart {}) {
                return Err(EngineError::Producer(
                    "only the restart notice can be dismissed; other waiting messages go with \
                     the next run"
                        .into(),
                ));
            }
            if !pending(found) || !found.claims.is_empty() || found.admission.is_some() {
                return Ok(false);
            }
            engine.append_direct(
                session,
                None,
                origin,
                Event::ProducerMessageDiscarded {
                    message_id: message,
                    reminder: None,
                    producer_owner: ProducerOwner::Restart {},
                },
            )?;
            engine.inner.store.persist_buffered_session(session)?;
            Ok(true)
        })
        .await
    }

    /// Starts the startup scan (`docs/site/specs/restart-recovery.md`
    /// section 7) as a status task, once per engine.
    pub fn spawn_restart_scan(&self) {
        if self
            .inner
            .restart_scan_started
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return;
        }
        let engine = self.clone();
        tokio::spawn(async move {
            engine.restart_scan().await;
        });
    }

    /// The startup scan: adopts the roots a restart cut off within
    /// `[restart_recovery] scan_window`, reading the activity journals
    /// the window covers and the wait markers, opening no unrelated tree, and with
    /// `auto_resume` resumes them all at once. Returns the sessions it
    /// adopted and those it resumed.
    pub(crate) async fn restart_scan(&self) -> (Vec<SessionId>, Vec<SessionId>) {
        let config = self.inner.config.load().runtime.restart_recovery;
        let Some(window) = config.scan_window.window() else {
            return (Vec::new(), Vec::new());
        };
        let Ok(window) = jiff::SignedDuration::try_from(window) else {
            return (Vec::new(), Vec::new());
        };
        let since = jiff::Timestamp::now()
            .checked_sub(window)
            .unwrap_or(jiff::Timestamp::MIN);
        let _task = self
            .inner
            .status
            .start("Checking sessions a restart cut off", false);
        let store = std::sync::Arc::clone(&self.inner.store);
        let candidates = crate::blocking::off_worker(|| store.restart_candidates(since));
        let mut adopted = Vec::new();
        let mut held = HashSet::new();
        for meta in candidates {
            let id = meta.session_id;
            if !self.inner.store.is_owned(id)
                && (meta.status == SessionStatus::Running
                    || self.inner.store.restart_wait(id).ok().flatten().is_some())
            {
                match self.resume(id).await {
                    Ok(_) => adopted.push(id),
                    Err(error) => {
                        eprintln!(
                            "session {id} restart recovery failed: {}",
                            error.user_message()
                        );
                        continue;
                    }
                }
            }
            if matches!(
                self.held_reason(id),
                Some(Open::Known(HeldReason::Restarted { .. }))
            ) {
                held.insert(id);
            }
        }
        let mut resumed = Vec::new();
        if config.auto_resume {
            let origin = event_origin(SCAN_ORIGIN);
            let results = futures_util::future::join_all(held.iter().map(|id| {
                let origin = origin.clone();
                async move { (*id, self.resume_held_session(*id, origin).await) }
            }))
            .await;
            for (id, result) in results {
                match result {
                    Ok(true) => resumed.push(id),
                    Ok(false) => {}
                    Err(error) => eprintln!(
                        "session {id} could not resume after the restart: {}",
                        error.user_message()
                    ),
                }
            }
        }
        resumed.sort();
        (adopted, resumed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice(calls: usize, subagents: usize, acp: bool) -> RestartNotice {
        RestartNotice {
            at: jiff::Timestamp::UNIX_EPOCH,
            how: RestartHow::Crash,
            waiting: false,
            background_calls: (0..calls)
                .map(|index| KilledCall {
                    tool: "bash".into(),
                    what: format!("step {index}"),
                    job: format!("job_{index:08}"),
                })
                .collect(),
            subagents: (0..subagents)
                .map(|index| KilledSubagent {
                    title: format!("worker {index}"),
                    handle: format!("s_{index:04}"),
                })
                .collect(),
            acp,
        }
    }

    /// Each list names its first ten and counts the rest; an empty one is
    /// left out, and the ACP line comes only for an ACP agent.
    #[test]
    fn the_notice_names_ten_of_each_and_counts_the_rest() {
        let body = notice(12, 3, false).body();
        for index in 0..10 {
            assert!(body.contains(&format!("job job_{index:08}")), "{body}");
        }
        assert!(!body.contains("job_00000010"), "{body}");
        assert!(body.contains("and 2 more"), "{body}");
        for index in 0..3 {
            assert!(body.contains(&format!("(s_{index:04})")), "{body}");
        }
        assert!(!body.contains("Your own process"), "{body}");

        let quiet = notice(0, 0, false).body();
        assert!(!quiet.contains("also ended"), "{quiet}");
        assert!(!quiet.contains("background calls"), "{quiet}");

        let acp = notice(0, 1, true).body();
        assert!(acp.contains("Your own process"), "{acp}");
        assert!(!acp.contains("background calls"), "{acp}");
        assert!(acp.contains("(s_0000)"), "{acp}");
    }

    /// Detached jobs may outlive a restart in systemd scopes: the notice
    /// says so where commands ran, background calls or an ACP agent's own,
    /// and not where only subagents ended or nothing did.
    #[test]
    fn the_notice_mentions_detached_jobs_only_where_commands_ran() {
        assert!(notice(1, 0, false).body().contains("setsid"));
        assert!(notice(0, 0, true).body().contains("setsid"));
        assert!(!notice(0, 2, false).body().contains("setsid"));
        assert!(!notice(0, 0, false).body().contains("setsid"));
    }

    #[test]
    fn a_list_at_the_limit_counts_nothing_more() {
        let body = notice(10, 0, false).body();
        assert!(!body.contains("more"), "{body}");
        assert!(body.contains("job_00000009"), "{body}");
    }

    #[test]
    fn the_first_line_skips_blank_lines() {
        assert_eq!(first_line("\n  cargo test  \nnext", "x"), "cargo test");
        assert_eq!(first_line("  \n", "fallback"), "fallback");
    }
}
