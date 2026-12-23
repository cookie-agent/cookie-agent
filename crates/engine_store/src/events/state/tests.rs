//! The folds' rules on logs that reach them, each also compared with its scan
//! at every event.

use std::sync::Arc;

use cookie_agent_protocol::{
    AcpConfigOption, AcpDetachReason, AcpDetached, AcpSessionRecord, AcpSessionStart,
    AcpSessionUpdate, AdaptorId, AgentId, EventOrigin, EventPayload, ModelFinishReason,
    ModelSelection, PersistedModelTurn, ProducerDeliveryMode, ProducerIdempotencyKey,
    ProducerMessageId, ProducerOwner, ResolvedModelRef, RunId, SafeDisplayText, SessionId,
    SessionTitle, SessionTitleChange, Sha256Digest, StoredEvent,
};
use uuid::Uuid;

use super::{DelegatedTitle, LogState, Recorded, TakenInput, reference};
use crate::test_support::{agent_snapshot, run_selection};

fn agent(name: &str) -> AgentId {
    AgentId::new(name).unwrap()
}

/// `payloads` as a log, with its sequence numbers; each with its run, if any.
fn log(payloads: Vec<(Option<RunId>, EventPayload)>) -> Vec<Arc<StoredEvent>> {
    payloads
        .into_iter()
        .enumerate()
        .map(|(index, (run_id, payload))| {
            Arc::new(StoredEvent {
                engine_version: None,
                origin: Some(EventOrigin::new("engine:test").unwrap()),
                session_id: SessionId(Uuid::from_u128(7)),
                run_id,
                seq: index as u64 + 1,
                timestamp: jiff::Timestamp::new(index as i64 + 1, 0).unwrap(),
                payload,
            })
        })
        .collect()
}

fn fold(events: &[Arc<StoredEvent>]) -> LogState {
    reference::assert_every_event(events);
    let mut state = LogState::default();
    for event in events {
        state.observe(event);
    }
    state
}

fn started(name: &str, declaration: &str, session: &str) -> (Option<RunId>, EventPayload) {
    (
        None,
        EventPayload::AcpSessionStarted {
            record: AcpSessionRecord {
                agent: agent(name),
                runtime_id: "local".parse().unwrap(),
                runtime_agent: agent(declaration),
                acp_session_id: session.to_owned(),
                cwd: "/work".to_owned(),
                protocol_version: 2,
                agent_info: serde_json::Value::Null,
                how: AcpSessionStart::New,
                steering: true,
                forked_from: None,
                fork: Some(true),
                fork_point: Some(true),
                seeded_by_checkpoint: None,
            },
        },
    )
}

/// [`started`], the way `how` starts a session.
fn started_as(
    how: AcpSessionStart,
    name: &str,
    declaration: &str,
    session: &str,
) -> (Option<RunId>, EventPayload) {
    let (run, mut payload) = started(name, declaration, session);
    if let EventPayload::AcpSessionStarted { record } = &mut payload {
        record.how = how;
    }
    (run, payload)
}

fn updated(update: AcpSessionUpdate) -> (Option<RunId>, EventPayload) {
    (None, EventPayload::AcpSessionUpdated { update })
}

fn options(id: &str, value: &str) -> (Option<RunId>, EventPayload) {
    updated(AcpSessionUpdate {
        options: Some(vec![AcpConfigOption {
            kind: Default::default(),
            id: id.to_owned(),
            name: id.to_owned(),
            description: None,
            category: None,
            current_value: value.to_owned(),
            values: Vec::new(),
        }]),
        ..AcpSessionUpdate::default()
    })
}

fn pairs(values: &[(&str, &str)]) -> Vec<(String, String)> {
    values
        .iter()
        .map(|(id, value)| ((*id).to_owned(), (*value).to_owned()))
        .collect()
}

#[test]
fn recorded_options_are_the_latest_before_the_session_that_just_started() {
    let state = fold(&log(vec![started("a", "x", "one")]));
    assert_eq!(state.recorded_option_values(&agent("a"), &agent("x")), &[]);

    // What came before the latest session counts; what came after it does
    // not yet.
    let events = log(vec![
        options("before", "0"),
        started("a", "x", "one"),
        options("mode", "1"),
        options("mode", "2"),
        started("a", "x", "two"),
        options("mode", "3"),
    ]);
    let state = fold(&events);
    assert_eq!(
        state.recorded_option_values(&agent("a"), &agent("x")),
        pairs(&[("mode", "2")])
    );
    assert_eq!(state.recorded_option_values(&agent("b"), &agent("x")), &[]);
    assert_eq!(state.recorded_option_values(&agent("a"), &agent("y")), &[]);

    // A session with nothing recorded since passes on the one before it.
    let state = fold(&log(vec![
        started("a", "x", "one"),
        options("mode", "1"),
        started("a", "x", "two"),
        started("a", "x", "three"),
    ]));
    assert_eq!(
        state.recorded_option_values(&agent("a"), &agent("x")),
        pairs(&[("mode", "1")])
    );
}

#[test]
fn recorded_options_stop_at_an_earlier_session_of_another_agent_or_declaration() {
    for (name, declaration) in [("b", "x"), ("a", "y")] {
        let state = fold(&log(vec![
            started("a", "x", "one"),
            options("mode", "1"),
            started(name, declaration, "two"),
            started("a", "x", "three"),
        ]));
        assert_eq!(state.recorded_option_values(&agent("a"), &agent("x")), &[]);
    }
    // Though what the other agent's session recorded, right before this one
    // started, is what the scan meets first.
    let state = fold(&log(vec![
        started("b", "x", "one"),
        options("mode", "1"),
        started("a", "x", "two"),
    ]));
    assert_eq!(
        state.recorded_option_values(&agent("a"), &agent("x")),
        pairs(&[("mode", "1")])
    );
}

fn detached(session: &str, reason: AcpDetachReason) -> (Option<RunId>, EventPayload) {
    updated(AcpSessionUpdate {
        detached: Some(AcpDetached {
            acp_session_id: session.to_owned(),
            reason,
            message_id: Some("message".to_owned()),
        }),
        ..AcpSessionUpdate::default()
    })
}

#[test]
fn each_agent_keeps_its_latest_session_and_what_left_only_that_one_behind() {
    let state = fold(&log(vec![
        started("a", "x", "a-one"),
        started("b", "x", "b-one"),
        detached("a-one", AcpDetachReason::Forked),
        detached("b-one", AcpDetachReason::Reverted),
        detached("nobody", AcpDetachReason::Reverted),
    ]));
    let of = |name: &str| state.acp_agent(&agent(name)).unwrap();
    assert_eq!(of("a").detached.len(), 1);
    assert_eq!(of("a").detached[0].reason, AcpDetachReason::Forked);
    assert_eq!(of("b").detached[0].reason, AcpDetachReason::Reverted);
    assert!(state.acp_agent(&agent("c")).is_none());

    // A new session of the agent leaves nothing behind.
    let state = fold(&log(vec![
        started("a", "x", "a-one"),
        detached("a-one", AcpDetachReason::Forked),
        started("a", "x", "a-two"),
    ]));
    let known = state.acp_agent(&agent("a")).unwrap();
    assert_eq!(known.record.acp_session_id, "a-two");
    assert!(known.detached.is_empty());
}

#[test]
fn prompt_context_is_kept_per_agent() {
    let context = |text: &str| {
        updated(AcpSessionUpdate {
            prompt_context: Some(vec![text.to_owned()]),
            ..AcpSessionUpdate::default()
        })
    };
    let state = fold(&log(vec![
        started("a", "x", "a-one"),
        context("of a"),
        started("b", "x", "b-one"),
        context("of b"),
        // Back to `a`, which composes nothing as it resumes.
        started_as(AcpSessionStart::Resumed, "a", "x", "a-one"),
    ]));
    let of = |name: &str| {
        state
            .acp_agent(&agent(name))
            .unwrap()
            .prompt_context
            .as_deref()
            .cloned()
    };
    assert_eq!(of("a"), Some(vec!["of a".to_owned()]));
    assert_eq!(of("b"), Some(vec!["of b".to_owned()]));
    assert_eq!(state.acp_prompt_context(&agent("a")), ["of a".to_owned()]);
    assert!(state.acp_prompt_context(&agent("stranger")).is_empty());
}

#[test]
fn a_session_that_starts_afresh_has_been_given_no_context() {
    let context = updated(AcpSessionUpdate {
        prompt_context: Some(vec!["of a-one".to_owned()]),
        ..AcpSessionUpdate::default()
    });
    let given = |how| {
        fold(&log(vec![
            started("a", "x", "a-one"),
            context.clone(),
            started_as(how, "a", "x", "a-two"),
        ]))
        .acp_prompt_context(&agent("a"))
        .to_vec()
    };
    assert!(given(AcpSessionStart::New).is_empty());
    assert!(given(AcpSessionStart::Subagent).is_empty());
    for how in [
        AcpSessionStart::Resumed,
        AcpSessionStart::Loaded,
        AcpSessionStart::Forked,
    ] {
        assert_eq!(given(how), ["of a-one".to_owned()], "{how:?}");
    }
}

fn committed(run: RunId, input_through_seq: u64) -> (Option<RunId>, EventPayload) {
    let selection = ModelSelection {
        model: "test/model".parse().unwrap(),
        variant: None,
    };
    (
        Some(run),
        EventPayload::ModelTurnCommitted {
            attempt_id: cookie_agent_protocol::AttemptId::new_v7(),
            model_turn_seq: 1,
            input_through_seq,
            resolved_model: ResolvedModelRef {
                model_id: selection.model.model_id().clone(),
                selection,
                provider_id: "test".parse().unwrap(),
                adapter_id: AdaptorId::OPENAI_COMPATIBLE,
                selection_fingerprint: Sha256Digest::of_bytes(b"fixture"),
            },
            turn: PersistedModelTurn {
                content: vec![],
                provider_options: Default::default(),
                finish_reason: ModelFinishReason::Stop,
                usage: Default::default(),
                response_metadata: Default::default(),
                provider_metadata: Default::default(),
                native_replay: None,
            },
            warnings: vec![],
            prefix_fingerprint: None,
        },
    )
}

#[test]
fn responses_reasoning_omission_warns_once_per_session() {
    use cookie_agent_protocol::SafeErrorMessage;

    let omitted = SafeErrorMessage::new(super::RESPONSES_REPLAY_OMITTED_REASONING_WARNING).unwrap();
    let other = SafeErrorMessage::new("another model warning").unwrap();
    let warnings = || vec![omitted.clone(), other.clone(), omitted.clone()];
    let mut first = warnings();
    LogState::default().dedup_model_warnings(&mut first);
    assert_eq!(first, [omitted.clone(), other.clone()]);

    let (run, mut turn) = committed(RunId::new_v7(), 0);
    if let EventPayload::ModelTurnCommitted { warnings, .. } = &mut turn {
        *warnings = first;
    }
    let events = log(vec![(run, turn), committed(RunId::new_v7(), 1)]);
    let restored: LogState = serde_json::from_value(serde_json::to_value(fold(&events)).unwrap())
        .expect("the warning flag survives in the state cache");
    let mut later = warnings();
    restored.dedup_model_warnings(&mut later);
    assert_eq!(later.as_slice(), std::slice::from_ref(&other));

    // Reading a branch cut before the warning does not inherit the flag.
    let mut reverted = warnings();
    fold(&events[..0]).dedup_model_warnings(&mut reverted);
    assert_eq!(reverted, [omitted, other]);
}

fn accepted(id: ProducerMessageId, owner: ProducerOwner, key: &str) -> EventPayload {
    EventPayload::ProducerMessageAccepted {
        message_id: id,
        producer_owner: owner,
        mode: ProducerDeliveryMode::Steer,
        idempotency_key: ProducerIdempotencyKey::new(key).unwrap(),
        description: SafeDisplayText::new("message").unwrap(),
        body: key.into(),
        reminder: None,
        agent_hop: None,
        retained_output: None,
    }
}

#[test]
fn input_since_a_boundary_is_what_was_applied_and_admitted_after_it() {
    let run = RunId::new_v7();
    let agent_owner = ProducerOwner::AcpAgent {
        agent: agent("a"),
        sender: None,
    };
    let other_owner = ProducerOwner::AcpAgent {
        agent: agent("b"),
        sender: None,
    };
    let (woken, gone) = (ProducerMessageId::new_v7(), ProducerMessageId::new_v7());
    let events = log(vec![
        (
            Some(run),
            EventPayload::UserInputSubmitted {
                content: "first".into(),
                client_input_id: None,
            },
        ),
        (
            Some(run),
            EventPayload::UserInputApplied { user_input_seq: 1 },
        ),
        committed(run, 2),
        (
            Some(run),
            EventPayload::UserInputSubmitted {
                content: "second".into(),
                client_input_id: None,
            },
        ),
        (Some(run), accepted(woken, agent_owner, "wake")),
        (Some(run), accepted(gone, other_owner, "gone")),
        (
            Some(run),
            EventPayload::UserInputApplied { user_input_seq: 4 },
        ),
        (
            Some(run),
            EventPayload::ProducerMessageAdmitted { message_id: woken },
        ),
        (
            Some(run),
            EventPayload::ProducerMessageAdmitted { message_id: gone },
        ),
    ]);
    let state = fold(&events);
    assert_eq!(state.input_boundary(), 2);
    let taken = |boundary| {
        state
            .inputs_since(boundary)
            .into_iter()
            .map(|input| match input {
                TakenInput::User { user_input_seq, .. } => user_input_seq,
                TakenInput::Producer { message_id, .. } if message_id == woken => 100,
                TakenInput::Producer { .. } => 200,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(taken(2), [4, 100, 200]);
    assert_eq!(taken(7), [100, 200]);
    assert_eq!(taken(8), [200]);
    assert!(taken(9).is_empty());
    assert!(state.woke_since(2));
    assert!(state.woke_since(7));
    assert!(state.woke_since(8), "`b`'s wake too");
    assert!(!state.woke_since(9));
}

#[test]
fn a_message_counts_as_unadmitted_until_a_run_admits_or_discards_it() {
    let run = RunId::new_v7();
    let message = ProducerMessageId::new_v7();
    let owner = ProducerOwner::AcpAgent {
        agent: agent("a"),
        sender: None,
    };
    let mut payloads = vec![(None, accepted(message, owner.clone(), "wake"))];
    assert!(fold(&log(payloads.clone())).producer_message_unadmitted());
    payloads.push((
        None,
        EventPayload::ProducerMessageDiscarded {
            message_id: message,
            reminder: None,
            producer_owner: owner.clone(),
        },
    ));
    assert!(!fold(&log(payloads.clone())).producer_message_unadmitted());

    let other = ProducerMessageId::new_v7();
    let admitted = vec![
        (None, accepted(other, owner, "other")),
        (
            Some(run),
            EventPayload::ProducerMessageAdmitted { message_id: other },
        ),
    ];
    assert!(!fold(&log(admitted)).producer_message_unadmitted());
}

#[test]
fn once_facts_are_found_by_their_keys() {
    let invocation = cookie_agent_protocol::InvocationId::new_v7();
    let other = cookie_agent_protocol::InvocationId::new_v7();
    let turns = |text: &str| {
        vec![cookie_agent_protocol::DelegatedContextTurn {
            role: cookie_agent_protocol::DelegatedContextRole::User,
            text: text.to_owned(),
        }]
    };
    let title = |text: &str| SessionTitle::new(text).unwrap();
    let delegated = |invocation_id, text: &str| {
        (
            None,
            EventPayload::SessionTitleCommitted {
                change: SessionTitleChange::DelegatedSet {
                    title: title(text),
                    invocation_id,
                },
                input_through_seq: 0,
            },
        )
    };
    let state = fold(&log(vec![
        (
            None,
            EventPayload::DelegatedContextSeeded {
                invocation_id: invocation,
                turns: turns("seed"),
            },
        ),
        (
            None,
            EventPayload::SkillLoaded {
                name: "deploy".to_owned(),
                rendered_body: "Do it.".to_owned(),
                source_path: "/skills/deploy".to_owned(),
                args: String::new(),
                base_dir: "/skills".to_owned(),
                supporting_files: Vec::new(),
            },
        ),
        delegated(invocation, "Child"),
    ]));
    assert_eq!(state.seed(invocation, &turns("seed")), Recorded::Same);
    assert_eq!(
        state.seed(invocation, &turns("else")),
        Recorded::Conflicting
    );
    assert_eq!(state.seed(other, &turns("seed")), Recorded::Absent);
    assert!(state.skill_loaded("deploy", b"Do it."));
    assert!(!state.skill_loaded("deploy", b"Do it again."));
    assert!(!state.skill_loaded("other", b"Do it."));
    assert_eq!(
        state.delegated_title(invocation, &title("Child")),
        DelegatedTitle::Same
    );
    assert_eq!(
        state.delegated_title(invocation, &title("Else")),
        DelegatedTitle::OtherOrigin
    );
    assert_eq!(
        state.delegated_title(other, &title("Child")),
        DelegatedTitle::OtherTitle
    );

    // A title anything but the delegation or the user set comes first.
    let state = fold(&log(vec![
        (
            None,
            EventPayload::SessionTitleCommitted {
                change: SessionTitleChange::FallbackSet {
                    title: title("Generated"),
                },
                input_through_seq: 0,
            },
        ),
        delegated(invocation, "Child"),
    ]));
    assert_eq!(
        state.delegated_title(invocation, &title("Child")),
        DelegatedTitle::OtherTitle
    );
    assert_eq!(
        fold(&log(vec![started("a", "x", "one")])).delegated_title(invocation, &title("Child")),
        DelegatedTitle::Absent
    );
}

/// A revert folds what stays again, so what the cut removed is forgotten and
/// what it kept, however far back, is still there.
#[test]
fn a_revert_folds_what_stays_again() {
    let directory = tempfile::tempdir().unwrap();
    let origin = || EventOrigin::new("engine:test").unwrap();
    let session = SessionId(Uuid::from_u128(7));
    let agent_record = agent_snapshot("test", cookie_agent_protocol::AgentMode::Primary);
    let log = crate::events::EventLog::create(
        directory.path().join("events.jsonl"),
        session,
        origin(),
        EventPayload::SessionCreated {
            delegation_ceiling: None,
            inherited_models: Vec::new(),
            cron: None,
            webhook: None,
            history_format: cookie_agent_protocol::HISTORY_FORMAT,
            short_id: "test_00000000".into(),
            origin: cookie_agent_protocol::SessionOrigin::Root,
            cwd_identity: cookie_agent_protocol::CwdIdentity::new("workspace:test").unwrap(),
            creation_selection: run_selection("test"),
            revisions: cookie_agent_protocol::RuntimeRevisions {
                runtime_revision: format!("sha256:{}", "1".repeat(64)).parse().unwrap(),
                catalog_revision: format!("sha256:{}", "2".repeat(64)).parse().unwrap(),
                provider_state_revision: format!("sha256:{}", "3".repeat(64)).parse().unwrap(),
                model_revision: format!("sha256:{}", "4".repeat(64)).parse().unwrap(),
                agent_revision: format!("sha256:{}", "5".repeat(64)).parse().unwrap(),
                recipe_registry_revision: format!("sha256:{}", "6".repeat(64)).parse().unwrap(),
                manifest_revision: crate::test_support::manifest_of(
                    &agent_record.fallback_chain[0],
                ),
            },
            creation_agent: Some(Box::new(agent_record)),
        },
    )
    .unwrap();
    let append = |payload: (Option<RunId>, EventPayload)| {
        log.append(payload.0, origin(), payload.1).unwrap();
    };
    append(started("a", "x", "one"));
    append(options("mode", "kept"));
    let cut = log.physical_tip_seq();
    append(started("a", "x", "two"));
    append(options("mode", "removed"));
    append(detached("two", AcpDetachReason::Reverted));
    assert_eq!(
        log.state()
            .acp_agent(&agent("a"))
            .unwrap()
            .record
            .acp_session_id,
        "two"
    );

    let capability = log.write_capability.clone().unwrap();
    log.truncate_after(&capability, cut).unwrap();
    let state = log.state();
    let known = state.acp_agent(&agent("a")).unwrap();
    assert_eq!(known.record.acp_session_id, "one");
    assert!(known.detached.is_empty());
    reference::assert_every_event(&log.event_snapshot());

    // And it goes on from there.
    append(started("a", "x", "three"));
    assert_eq!(
        log.state().recorded_option_values(&agent("a"), &agent("x")),
        pairs(&[("mode", "kept")])
    );
    reference::assert_every_event(&log.event_snapshot());
}

fn run_started(run: RunId) -> (Option<RunId>, EventPayload) {
    (
        Some(run),
        EventPayload::RunStarted {
            client_run_id: cookie_agent_protocol::ClientRunId::new(format!("run-{run}")).unwrap(),
            selection: run_selection("test"),
            agent: Some(Box::new(agent_snapshot(
                "test",
                cookie_agent_protocol::AgentMode::Primary,
            ))),
            revisions: None,
            internal_agents: Vec::new(),
            input_through_seq: 0,
        },
    )
}

fn finished(
    run: RunId,
    outcome: cookie_agent_protocol::RunOutcome,
) -> (Option<RunId>, EventPayload) {
    (Some(run), EventPayload::run_finished(outcome))
}

fn failed() -> cookie_agent_protocol::RunOutcome {
    cookie_agent_protocol::RunOutcome::Failed {
        error: cookie_agent_protocol::SafeErrorMessage::new("model failed").unwrap(),
        model_error: None,
        resolved_model: None,
    }
}

/// `payloads` as a log whose events at `origins` (1-based seq, origin) were
/// recorded under those origins.
fn log_with_origins(
    payloads: Vec<(Option<RunId>, EventPayload)>,
    origins: &[(u64, &str)],
) -> Vec<Arc<StoredEvent>> {
    log(payloads)
        .into_iter()
        .map(|event| {
            let Some((_, origin)) = origins.iter().find(|(seq, _)| *seq == event.seq) else {
                return event;
            };
            let mut event = event.as_ref().clone();
            event.origin = Some(EventOrigin::new(*origin).unwrap());
            Arc::new(event)
        })
        .collect()
}

/// A run a restart ended counts for nothing in the streak, and a restart's
/// hold and its resume keep the failures before them, so the resumed run's
/// failure counts on from there; the steered input that run never reached
/// is carried to the next run, which takes it. A clean shutdown's cancel
/// does the same as a crash's interruption.
#[test]
fn a_restart_keeps_the_streak_and_carries_the_unreached_input() {
    for (end, origin) in [
        (
            cookie_agent_protocol::RunOutcome::Interrupted {
                reason: Some(
                    cookie_agent_protocol::SafeErrorMessage::new(
                        cookie_agent_protocol::RESTART_INTERRUPT_REASON,
                    )
                    .unwrap(),
                ),
            },
            "engine:recovery",
        ),
        (
            cookie_agent_protocol::RunOutcome::Cancelled { reason: None },
            cookie_agent_protocol::SHUTDOWN_CANCEL_ORIGIN,
        ),
    ] {
        let (first, cut, resumed) = (RunId::new_v7(), RunId::new_v7(), RunId::new_v7());
        let events = log_with_origins(
            vec![
                run_started(first),
                finished(first, failed()),
                run_started(cut),
                (
                    Some(cut),
                    EventPayload::UserInputAdmitted {
                        content: "never reached".into(),
                        client_input_id: None,
                    },
                ),
                finished(cut, end),
                (
                    None,
                    EventPayload::AutomaticRunsHeld {
                        reason: cookie_agent_protocol::Open::Known(
                            cookie_agent_protocol::HeldReason::Restarted {
                                how: cookie_agent_protocol::RestartHow::Crash,
                                background_calls: 0,
                                subagents: 0,
                            },
                        ),
                    },
                ),
                (None, EventPayload::AutomaticRunsResumed {}),
                run_started(resumed),
                finished(resumed, failed()),
            ],
            &[(5, origin)],
        );
        let held = fold(&events[..6]);
        assert!(held.run_streak().held);
        assert_eq!(held.run_streak().failures, 1);
        assert_eq!(
            held.carried_inputs()
                .iter()
                .map(|event| event.seq)
                .collect::<Vec<_>>(),
            [4]
        );
        let resumed_state = fold(&events[..8]);
        assert!(!resumed_state.run_streak().held);
        assert_eq!(resumed_state.run_streak().failures, 1);
        assert!(resumed_state.carried_inputs().is_empty());
        assert_eq!(fold(&events).run_streak().failures, 2);
    }

    // Another engine cancel ends the streak and carries nothing.
    let (first, cancelled) = (RunId::new_v7(), RunId::new_v7());
    let events = log(vec![
        run_started(first),
        finished(first, failed()),
        run_started(cancelled),
        (
            Some(cancelled),
            EventPayload::UserInputAdmitted {
                content: "dropped".into(),
                client_input_id: None,
            },
        ),
        finished(
            cancelled,
            cookie_agent_protocol::RunOutcome::Cancelled { reason: None },
        ),
    ]);
    let state = fold(&events);
    assert_eq!(state.run_streak().failures, 0);
    assert!(state.carried_inputs().is_empty());
}

/// The selection of the run whose prompt is in force outlives the runs after
/// it that composed none (`docs/site/specs/session-setup.md` section 5.2), so
/// a refresh point compares with it however many runs ago it was, and a
/// reread state file keeps it.
#[test]
fn the_prompt_in_force_keeps_its_runs_selection_through_later_runs() {
    let lean = |run: RunId, selection: &cookie_agent_protocol::RunSelection| {
        (
            Some(run),
            EventPayload::RunStarted {
                client_run_id: cookie_agent_protocol::ClientRunId::new(format!("lean-{run}"))
                    .unwrap(),
                selection: selection.clone(),
                agent: None,
                revisions: None,
                internal_agents: Vec::new(),
                input_through_seq: 1,
            },
        )
    };
    let composed = |run: RunId, prompt: &str| {
        (
            Some(run),
            EventPayload::SystemPromptComposed {
                composed_prompt: prompt.into(),
                prompt_fingerprint: Sha256Digest::of_bytes(prompt.as_bytes()),
                blocks: Some(Vec::new()),
            },
        )
    };
    let finished = |run: RunId| {
        (
            Some(run),
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::completed(None)),
        )
    };
    let composer = run_selection("composer");
    let other = run_selection("other");
    let first = RunId::new_v7();
    let mut payloads = vec![
        lean(first, &composer),
        composed(first, "First prompt."),
        finished(first),
    ];
    for _ in 0..20 {
        let run = RunId::new_v7();
        payloads.extend([lean(run, &other), finished(run)]);
    }
    let state = fold(&log(payloads.clone()));
    assert_eq!(state.prompt_in_force().map(|event| event.seq), Some(2));
    assert_eq!(state.prompt_in_force_selection(), Some(&composer));
    let reread: LogState = serde_json::from_value(serde_json::to_value(&state).unwrap()).unwrap();
    assert_eq!(reread.prompt_in_force_selection(), Some(&composer));

    // A run that composes its own prompt takes it over.
    let last = RunId::new_v7();
    payloads.extend([lean(last, &other), composed(last, "Last prompt.")]);
    let state = fold(&log(payloads));
    assert_eq!(state.prompt_in_force_selection(), Some(&other));
}

/// A delegate call reported its child's result when the call ended with it in
/// the foreground; one moved to the background, or ended with another
/// session's result or none, did not.
#[test]
fn a_delegate_call_that_ended_with_its_childs_result_reported_it() {
    use cookie_agent_protocol::{
        AssistantToolCallRef, DelegateRequestPayload, DelegationReservation, InvocationId,
        PersistedToolResult, ToolBackground, ToolBackgroundState, ToolCallId, ToolCallTermination,
        ToolTerminationOutcome,
    };
    let run = RunId::new_v7();
    let child = SessionId::new_v7();
    let result = |metadata: SessionId, background: bool| PersistedToolResult {
        title: SafeDisplayText::new("Delegate").unwrap(),
        output: String::new(),
        display: Vec::new(),
        background: background.then_some(ToolBackground {
            state: ToolBackgroundState::SelfReporting,
            by: cookie_agent_protocol::BackgroundActor::User,
            job: None,
        }),
        retained_output: None,
        metadata: serde_json::json!({ "session_id": metadata }),
        attachments: Vec::new(),
        additional_messages: Vec::new(),
        loaded_tools: Vec::new(),
    };
    let ended = |call: ToolCallId, result: Option<PersistedToolResult>| {
        (
            Some(run),
            EventPayload::ToolCallTerminated {
                termination: ToolCallTermination {
                    tool_call_id: call,
                    owner: AssistantToolCallRef {
                        model_turn_seq: 1,
                        content_index: 0,
                        model_call_id: cookie_agent_protocol::ModelCallId::new("call").unwrap(),
                        provider_item_id: None,
                    },
                    outcome: ToolTerminationOutcome::Completed,
                    result,
                    error: None,
                    presentation: None,
                },
            },
        )
    };
    let mut expected = std::collections::HashSet::new();
    let mut payloads = Vec::new();
    for (result, reported) in [
        (Some(result(child, false)), true),
        (Some(result(child, true)), false),
        (Some(result(SessionId::new_v7(), false)), false),
        (None, false),
    ] {
        let call = ToolCallId::new_v7();
        payloads.push((
            Some(run),
            EventPayload::DelegationReserved {
                reservation: DelegationReservation {
                    invocation_id: InvocationId::new_v7(),
                    parent_session_id: SessionId(Uuid::from_u128(7)),
                    parent_run_id: run,
                    parent_tool_call_id: call,
                    child_session_id: child,
                },
                child_agent: None,
                selection: Some(run_selection("test")),
                inherited_models: Vec::new(),
                revisions: None,
                cache_strategies: Vec::new(),
                request_fingerprint: Sha256Digest::of_bytes(b"request"),
                request: DelegateRequestPayload {
                    description: "Child".into(),
                    prompt: "Work.".into(),
                    title: SessionTitle::new("Child").unwrap(),
                    resume_session_id: None,
                    inherit_context: false,
                    background: false,
                    seeded_context: Vec::new(),
                    staged_skill: None,
                    model: None,
                    effort: None,
                },
            },
        ));
        payloads.push(ended(call, result));
        if reported {
            expected.insert(call);
        }
    }
    // Another tool's result can name the session too.
    payloads.push(ended(ToolCallId::new_v7(), Some(result(child, false))));
    assert_eq!(*fold(&log(payloads)).harvest().reported(), expected);
}
