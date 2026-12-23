use std::time::Duration;

use crate::ui::transcript::*;

use cookie_agent_protocol::{
    AttemptId, EventPayload, GoalId, GoalRequirementStatus, ProducerMessageId, RunId, SessionId,
    ToolCallId,
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use crate::ClientDelivery;

use crate::markdown::PlainHighlighter;

use crate::state::SessionState;

use crate::ui::app::*;

use crate::ui::terminal_layout_with_tree_rows;

use cookie_agent_protocol::{InputDelivery, MessageFrame, QueueItemKind, SessionMeta};

use cookie_agent_client_state::queue_box::QueueRowAction;

use super::support::*;

#[tokio::test]
async fn pending_lane_tracks_admit_promote_and_recall_events() {
    let (mut app, session, run) = app_with_active_run().await;
    for (seq, input) in ["alpha", "beta", "gamma"].iter().enumerate() {
        assert!(
            app.store
                .apply_event(admitted(session, seq as u64 + 1, run, input))
        );
    }
    assert_eq!(pending_texts(&app, session), ["alpha", "beta", "gamma"]);

    // Promotion removes the oldest lane entry positionally and renders
    // the user row exactly once, as it always has.
    app.handle_delivery(live_event(user_input(session, 4, run, "alpha")))
        .await;
    assert_eq!(pending_texts(&app, session), ["beta", "gamma"]);
    let rendered: Vec<&str> = app.store.sessions[&session]
        .transcript
        .iter()
        .filter_map(|item| match item {
            TranscriptItem::User { markdown, .. } => Some(markdown.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(rendered, ["alpha"]);

    // Recall removes the admission it names.
    app.handle_delivery(live_event(recalled(session, 5, run, 3, "gamma")))
        .await;
    assert_eq!(pending_texts(&app, session), ["beta"]);

    // A recall that names no lane entry leaves the lane alone.
    app.handle_delivery(live_event(recalled(session, 6, run, 1, "alpha")))
        .await;
    assert_eq!(pending_texts(&app, session), ["beta"]);
    app.handle_delivery(live_event(recalled(session, 7, run, 2, "beta")))
        .await;
    assert!(pending_texts(&app, session).is_empty());
}

#[tokio::test]
async fn producer_started_tool_loop_promotes_steers_without_composer_restore_and_replays() {
    let session = SessionId::new_v7();
    let run = run_id();
    let message_id = ProducerMessageId::new_v7();
    let first_attempt = AttemptId::new_v7();
    let second_attempt = AttemptId::new_v7();
    let tool_call_id = ToolCallId::new_v7();
    let producer_owner = ProducerOwner::external(
        cookie_agent_protocol::ProducerSource::plugin("goal-scheduler").unwrap(),
        cookie_agent_protocol::ProducerName::default_name(),
    );
    let mut first_commit = turn_committed(
        session,
        8,
        run,
        first_attempt,
        1,
        vec![tool_part("continue-goal")],
        Vec::new(),
        None,
    );
    let EventPayload::ModelTurnCommitted { turn, .. } = &mut first_commit.payload else {
        unreachable!("turn fixture")
    };
    turn.finish_reason = cookie_agent_protocol::ModelFinishReason::ToolCalls;
    let events = vec![
        session_created(session, 1),
        producer_accepted(
            session,
            2,
            message_id,
            producer_owner.clone(),
            ProducerDeliveryMode::Queue,
            "begin scheduled goal",
            None,
        ),
        run_started_with_suffix(session, 3, run, vec![resolved_model(None)]),
        // This steer is pending before producer admission. The producer
        // admission, not this lane entry, is the run's initial input.
        admitted(session, 4, run, "first steer"),
        event(
            session,
            5,
            run,
            EventPayload::ProducerMessageAdmitted { message_id },
        ),
        user_input(session, 6, run, "first steer"),
        attempt_started(session, 7, run, first_attempt, None),
        first_commit,
        event(
            session,
            9,
            run,
            EventPayload::ProducerMessageConsumed {
                message_id,
                run_id: run,
            },
        ),
        tool_started_at(
            session,
            10,
            run,
            tool_call_id,
            1,
            "continue-goal",
            0,
            "bash",
            Some("continue-goal"),
        ),
        tool_terminated(
            session,
            11,
            run,
            tool_call_id,
            1,
            "continue-goal",
            cookie_agent_protocol::ToolTerminationOutcome::Completed,
        ),
        admitted(session, 12, run, "second steer"),
        user_input(session, 13, run, "second steer"),
        attempt_started(session, 14, run, second_attempt, None),
        turn_committed(
            session,
            15,
            run,
            second_attempt,
            2,
            vec![text_part("goal complete")],
            Vec::new(),
            None,
        ),
        event(
            session,
            16,
            run,
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::completed(Some(
                "goal complete".into(),
            ))),
        ),
    ];
    assert!(
        !events[..5]
            .iter()
            .any(|event| matches!(event.payload, EventPayload::UserInputSubmitted { .. }))
    );

    let mut live = test_app().await;
    live.selected = Some(session);
    live.tree_root = Some(session);
    for event in events.iter().cloned() {
        let seq = event.seq;
        live.handle_delivery(live_event(event)).await;
        if matches!(seq, 6 | 13) {
            assert!(pending_texts(&live, session).is_empty());
            assert!(live.input.as_str().is_empty());
        }
    }
    assert!(live.input.as_str().is_empty());
    assert!(!live.status.contains("restored to the composer"));

    let live_state = &live.store.sessions[&session];
    let producer_rows = live_state
        .transcript
        .iter()
        .filter(|item| {
            matches!(
                item,
                TranscriptItem::ProducerMessage {
                    message_id: row_id,
                    producer_owner: row_owner,
                    mode: ProducerDeliveryMode::Queue,
                    status: crate::state::ProducerMessageStatus::Consumed,
                    ..
                } if *row_id == message_id && row_owner == &producer_owner
            )
        })
        .count();
    assert_eq!(producer_rows, 1);
    assert_eq!(assistant_projection(live_state).len(), 1);
    assert_eq!(
        assistant_projection(live_state)[0].0,
        attribution(None).header(&crate::state::ModelDisplayNames::default())
    );
    let live_transcript = snapshot_lines(&transcript_layout(live_state, None, 100).lines);

    let mut replay = test_app().await;
    replay.selected = Some(session);
    replay.tree_root = Some(session);
    replay
        .handle_delivery(ClientDelivery::ReplayStart {
            session_id: session,
            generation: 0,
            final_seq: 16,
            rebuild: true,
            history: None,
        })
        .await;
    for event in events {
        replay
            .handle_delivery(ClientDelivery::ReplayEvent {
                session_id: session,
                generation: 0,
                final_seq: 16,
                event: Box::new(event),
            })
            .await;
    }
    replay
        .handle_delivery(ClientDelivery::ReplayEnd {
            session_id: session,
            generation: 0,
            final_seq: 16,
        })
        .await;

    let replayed_state = &replay.store.sessions[&session];
    assert!(replayed_state.pending_inputs.is_empty());
    assert!(replay.input.as_str().is_empty());
    assert!(!replay.status.contains("restored to the composer"));
    assert_eq!(
        assistant_projection(replayed_state),
        assistant_projection(live_state)
    );
    assert_eq!(
        snapshot_lines(&transcript_layout(replayed_state, None, 100).lines),
        live_transcript
    );
    assert_eq!(
        replayed_state
            .transcript
            .iter()
            .filter(|item| matches!(
                item,
                TranscriptItem::ProducerMessage {
                    message_id: row_id,
                    status: crate::state::ProducerMessageStatus::Consumed,
                    ..
                } if *row_id == message_id
            ))
            .count(),
        1
    );
}

#[tokio::test]
async fn goal_reminders_show_their_description_in_the_transcript() {
    use cookie_agent_protocol::{GoalReminderIdentity, GoalReminderKind};

    for (kind, label, body) in [
        (
            GoalReminderKind::Started,
            "Goal started: finish the parser",
            "Continue the root goal.",
        ),
        (
            GoalReminderKind::Continuation,
            "Goal reminder: finish the parser",
            "Goal started. Pursue the new root objective below.",
        ),
    ] {
        let (mut app, session, run) = app_with_active_run().await;
        let message_id = ProducerMessageId::new_v7();
        let goal_id = GoalId::new_v7();
        app.store.sessions.get_mut(&session).unwrap().goal = Some(GoalState {
            goal_id,
            objective: "finish the parser".into(),
            revision: 1,
            ..test_goal(GoalStatus::Active, Vec::new())
        });
        let mut accepted = producer_accepted(
            session,
            1,
            message_id,
            ProducerOwner::Goal { goal_id },
            ProducerDeliveryMode::Steer,
            body,
            Some(GoalReminderIdentity {
                goal_id,
                revision: 1,
                kind,
            }),
        );
        if let EventPayload::ProducerMessageAccepted { description, .. } = &mut accepted.payload {
            *description = cookie_agent_protocol::SafeDisplayText::new(label).unwrap();
        }
        let events = [
            accepted,
            event(
                session,
                2,
                run,
                EventPayload::ProducerMessageAdmitted { message_id },
            ),
            event(
                session,
                3,
                run,
                EventPayload::ProducerMessagesClaimed {
                    message_ids: vec![message_id],
                },
            ),
            event(
                session,
                4,
                run,
                EventPayload::ProducerMessagesReleased { claim_seq: 3 },
            ),
            event(
                session,
                5,
                run,
                EventPayload::ProducerMessagesClaimed {
                    message_ids: vec![message_id],
                },
            ),
            turn_committed(
                session,
                6,
                run,
                AttemptId::new_v7(),
                1,
                Vec::new(),
                Vec::new(),
                None,
            ),
            event(
                session,
                7,
                run,
                EventPayload::ProducerMessagesReleased { claim_seq: 5 },
            ),
            event(
                session,
                8,
                run,
                EventPayload::ProducerMessageConsumed {
                    message_id,
                    run_id: run,
                },
            ),
        ];
        let mut cache = LayoutCache::default();
        for stored in events {
            assert!(app.store.apply_event(stored));
            let state = &app.store.sessions[&session];
            let status = state
                .transcript
                .iter()
                .find_map(|item| match item {
                    TranscriptItem::ProducerMessage { status, .. } => Some(*status),
                    _ => None,
                })
                .unwrap();
            ensure_cached_transcript_layout(
                &mut cache,
                session,
                state,
                None,
                None,
                80,
                &Theme::default(),
                &PlainHighlighter,
                crate::state::EventLevel::Warning,
                0,
                &crate::state::ModelDisplayNames::default(),
            );
            let rendered = snapshot_lines(&cache.layout.lines.to_vec());
            let visible = matches!(
                status,
                ProducerMessageStatus::Claimed | ProducerMessageStatus::Consumed
            );
            assert_eq!(rendered.matches(label).count(), usize::from(visible));
            assert!(
                !rendered.contains(body),
                "metadata, not the opposite body prefix, selects the label"
            );
            assert!(cache.layout.user_regions.is_empty());
            assert!(state.pending_inputs.is_empty());
            assert!(state.voided_inputs.is_empty());
            if visible {
                assert!(!rendered.contains(" · claimed"));
                assert!(!rendered.contains(" · consumed"));
                let expanded = HashSet::from([BlockId::ProducerMessage(message_id)]);
                let expanded = snapshot_lines(&transcript_layout(state, Some(&expanded), 80).lines);
                assert!(expanded.contains(body));
                assert!(
                    expanded.contains(if status == ProducerMessageStatus::Claimed {
                        " · claimed"
                    } else {
                        " · consumed"
                    })
                );
            }
        }
    }
}

#[tokio::test]
async fn producer_claims_hide_their_transcript_rows_until_consumed() {
    let (mut app, session, run) = app_with_active_run().await;
    let plugin_id = ProducerMessageId::new_v7();
    let control_id = ProducerMessageId::new_v7();
    let plugin = ProducerOwner::external(
        cookie_agent_protocol::ProducerSource::plugin("claim-test").unwrap(),
        cookie_agent_protocol::ProducerName::default_name(),
    );
    let cancelled = test_goal(GoalStatus::Cancelled, Vec::new());
    let control = ProducerOwner::GoalControl {
        goal_id: cancelled.goal_id,
    };
    app.store.sessions.get_mut(&session).unwrap().goal = Some(cancelled);
    for accepted in [
        producer_accepted(
            session,
            1,
            plugin_id,
            plugin.clone(),
            ProducerDeliveryMode::Queue,
            "plugin pending body",
            None,
        ),
        producer_accepted(
            session,
            3,
            control_id,
            control.clone(),
            ProducerDeliveryMode::Steer,
            "Goal cancelled. Stop pursuing the objective.",
            None,
        ),
    ] {
        if accepted.seq == 3 {
            assert!(
                app.store
                    .apply_event(admitted(session, 2, run, "user waiting"))
            );
        }
        assert!(app.store.apply_event(accepted));
    }
    for (seq, message_id) in [(4, plugin_id), (5, control_id)] {
        assert!(app.store.apply_event(event(
            session,
            seq,
            run,
            EventPayload::ProducerMessageAdmitted { message_id }
        )));
    }
    assert!(app.store.apply_event(event(
        session,
        6,
        run,
        EventPayload::ProducerMessagesClaimed {
            message_ids: vec![plugin_id, control_id],
        }
    )));
    let transcript =
        snapshot_lines(&transcript_layout(&app.store.sessions[&session], None, 100).lines);
    assert!(!transcript.contains("plugin pending body"));
    assert!(!transcript.contains("Goal cancelled. Stop pursuing the objective."));
    assert!(app.store.apply_event(event(
        session,
        7,
        RunId::new_v7(),
        EventPayload::ProducerMessagesReleased { claim_seq: 6 }
    )));
    assert!(app.store.apply_event(event(
        session,
        8,
        run,
        EventPayload::ProducerMessagesReleased { claim_seq: 6 }
    )));

    assert!(app.store.apply_event(runless_event(
        session,
        9,
        EventPayload::ProducerMessageDiscarded {
            message_id: plugin_id,
            producer_owner: plugin,
            reminder: None,
        }
    )));
    assert!(app.store.apply_event(event(
        session,
        10,
        run,
        EventPayload::ProducerMessagesClaimed {
            message_ids: vec![control_id]
        }
    )));
    assert!(app.store.apply_event(turn_committed(
        session,
        11,
        run,
        AttemptId::new_v7(),
        1,
        Vec::new(),
        Vec::new(),
        None
    )));
    assert!(app.store.apply_event(event(
        session,
        12,
        run,
        EventPayload::ProducerMessagesReleased { claim_seq: 10 }
    )));
    assert!(app.store.apply_event(runless_event(
        session,
        13,
        EventPayload::ProducerMessageDiscarded {
            message_id: control_id,
            producer_owner: control,
            reminder: None,
        }
    )));
    let history =
        snapshot_lines(&transcript_layout(&app.store.sessions[&session], None, 100).lines);
    assert_eq!(
        history
            .matches("Goal cancelled. Stop pursuing the objective.")
            .count(),
        0
    );
    let expanded = HashSet::from([BlockId::ProducerMessage(control_id)]);
    let expanded = snapshot_lines(
        &transcript_layout(&app.store.sessions[&session], Some(&expanded), 100).lines,
    );
    assert!(expanded.contains("Goal cancelled. Stop pursuing the objective."));
    assert!(history.contains("goal control"));
    assert!(!history.contains("Continue"));
    assert!(!history.contains("plugin pending body"));
    assert!(app.input.as_str().is_empty());
}

#[tokio::test]
async fn recall_removes_the_admission_it_names() {
    let (mut app, session, run) = app_with_active_run().await;
    assert!(app.store.apply_event(admitted(session, 1, run, "alpha")));
    assert!(app.store.apply_event(admitted(session, 2, run, "beta")));
    // Recalling the oldest entry leaves the newest, exactly like the
    // engine.
    app.handle_delivery(live_event(recalled(session, 3, run, 1, "alpha")))
        .await;
    assert_eq!(pending_texts(&app, session), ["beta"]);
    // A promotion payload naming the newest entry still graduates the
    // oldest.
    app.handle_delivery(live_event(user_input(session, 4, run, "anything")))
        .await;
    assert!(pending_texts(&app, session).is_empty());
}

#[tokio::test]
async fn duplicate_texts_resolve_by_position_not_identity() {
    let (mut app, session, run) = app_with_active_run().await;
    assert!(app.store.apply_event(admitted(session, 1, run, "same")));
    assert!(app.store.apply_event(admitted(session, 2, run, "same")));
    // Promotion takes the oldest duplicate; recall names the other.
    app.handle_delivery(live_event(user_input(session, 3, run, "same")))
        .await;
    assert_eq!(pending_texts(&app, session), ["same"]);
    app.handle_delivery(live_event(recalled(session, 4, run, 2, "same")))
        .await;
    assert!(pending_texts(&app, session).is_empty());
}

#[tokio::test]
async fn submit_sends_steer_and_the_strip_waits_for_admission() {
    let (mut app, session, _run) = app_with_active_run().await;
    app.submit_prompt("hold on".into());
    // No optimistic entry: the strip derives from engine events only.
    assert!(pending_texts(&app, session).is_empty());
    assert_eq!(app.queue_strip_height(), 0);
    assert!(app.input.as_str().is_empty());
}

#[tokio::test]
async fn pending_lane_rebuilds_from_replay_alone() {
    let (mut app, session, run) = app_with_active_run().await;
    // A rebuild replay derives the lane purely from events: no client
    // state survives or is consulted.
    app.handle_delivery(ClientDelivery::ReplayStart {
        session_id: session,
        generation: 0,
        final_seq: 2,
        rebuild: true,
        history: None,
    })
    .await;
    for seq in 1..=2 {
        app.handle_delivery(ClientDelivery::ReplayEvent {
            session_id: session,
            generation: 0,
            final_seq: 2,
            event: Box::new(admitted(session, seq, run, &format!("m{seq}"))),
        })
        .await;
    }
    app.handle_delivery(ClientDelivery::ReplayEnd {
        session_id: session,
        generation: 0,
        final_seq: 2,
    })
    .await;
    assert_eq!(pending_texts(&app, session), ["m1", "m2"]);
}

#[tokio::test]
async fn run_end_voids_pending_and_restores_the_composer() {
    let (mut app, session, run) = app_with_active_run().await;
    assert!(app.store.apply_event(admitted(session, 1, run, "first")));
    assert!(app.store.apply_event(admitted(session, 2, run, "second")));
    app.handle_delivery(live_event(event(
        session,
        3,
        run,
        EventPayload::run_finished(cookie_agent_protocol::RunOutcome::completed(None)),
    )))
    .await;
    // The engine voided the lane without per-entry events: the strip
    // clears and the text returns to the composer, FIFO order intact.
    assert!(pending_texts(&app, session).is_empty());
    assert_eq!(app.input.as_str(), "first\nsecond");
    assert!(app.status.contains("restored to the composer"));
}

#[tokio::test]
async fn replayed_run_end_never_restores_the_composer() {
    let (mut app, session, run) = app_with_active_run().await;
    for rebuild in [false, true] {
        let final_seq = 3;
        app.handle_delivery(ClientDelivery::ReplayStart {
            session_id: session,
            generation: 0,
            final_seq,
            rebuild,
            history: None,
        })
        .await;
        for replayed in [
            admitted(session, 1, run, "historical"),
            admitted(session, 2, run, "unsent"),
            event(
                session,
                3,
                run,
                EventPayload::run_finished(cookie_agent_protocol::RunOutcome::completed(None)),
            ),
        ] {
            app.handle_delivery(ClientDelivery::ReplayEvent {
                session_id: session,
                generation: 0,
                final_seq,
                event: Box::new(replayed),
            })
            .await;
        }
        app.handle_delivery(ClientDelivery::ReplayEnd {
            session_id: session,
            generation: 0,
            final_seq,
        })
        .await;
        assert!(pending_texts(&app, session).is_empty(), "rebuild={rebuild}");
        assert!(app.input.as_str().is_empty(), "rebuild={rebuild}");
        assert!(app.store.sessions[&session].voided_inputs.is_empty());
    }
}

#[tokio::test]
async fn run_end_in_a_background_session_restores_on_select() {
    let (mut app, session_a, _run_a) = app_with_active_run().await;
    let session_b = SessionId::new_v7();
    let run_b = run_id();
    app.store.sessions.insert(
        session_b,
        SessionState {
            active_run: Some(run_b),
            run_agent: Some(agent_id()),
            ..SessionState::default()
        },
    );
    assert!(
        app.store
            .apply_event(admitted(session_b, 1, run_b, "for b"))
    );
    app.handle_delivery(live_event(event(
        session_b,
        2,
        run_b,
        EventPayload::run_finished(cookie_agent_protocol::RunOutcome::Cancelled { reason: None }),
    )))
    .await;
    // The composer belongs to session A right now: B's text is parked,
    // not leaked, and its strip is cleared.
    assert!(app.input.as_str().is_empty());
    assert!(pending_texts(&app, session_b).is_empty());
    app.set_selected_session(session_b);
    assert_eq!(app.input.as_str(), "for b");
    let _ = session_a;
}

#[tokio::test]
async fn clicking_a_strip_entry_recalls_and_restores_the_returned_text() {
    // Startup uses the short-lived recording client; the live client
    // swaps in afterwards so the recall RPC can be answered.
    let (startup_client, _startup) = recording_client();
    let mut app = App::new(startup_client).await.expect("test app");
    app.settle_lists().await;
    let (client, recorded, incoming) = live_recording_client();
    app.client = client;
    app.install_initial_runtime(runtime_snapshot(
        "1",
        Vec::new(),
        vec![model_descriptor()],
        vec![descriptor("primary", true)],
    ));
    let session = SessionId::new_v7();
    let run = run_id();
    app.selected = Some(session);
    app.store.sessions.insert(
        session,
        SessionState {
            active_run: Some(run),
            run_agent: Some(agent_id()),
            ..SessionState::default()
        },
    );
    assert!(app.store.apply_event(admitted(session, 1, run, "first")));
    assert!(app.store.apply_event(admitted(session, 2, run, "second")));
    set_queue(
        &mut app,
        session,
        vec![
            queue_user(1, InputDelivery::Steer, "first"),
            queue_user(2, InputDelivery::Steer, "second"),
        ],
    );
    rendered_frame(&mut app, 80, 24);
    let hit = app.hit_map.queue_entries[0];
    app.handle_click(hit.rect.x, hit.rect.y).await;
    // A row click recalls exactly that row's input.
    let id = wait_for_recorded_request(&recorded, "session.recall_input", 1).await;
    assert_eq!(
        last_request_params(&recorded, "session.recall_input"),
        serde_json::json!({ "session": session, "seq": 1 })
    );
    incoming
        .send(MessageFrame::Value(serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "outcome": "recalled", "content": [{ "type": "text", "text": "first" }] }
        })))
        .expect("script recall response");
    let update = tokio::time::timeout(Duration::from_secs(2), app.rpc_updates_rx.recv())
        .await
        .expect("recall update timeout")
        .expect("recall update");
    app.handle_rpc_update(update);
    assert_eq!(app.input.as_str(), "first");
    assert!(app.status.contains("recalled message restored"));
    // The recalled event removes the entry from the strip itself.
    app.handle_delivery(live_event(event(
        session,
        3,
        run,
        EventPayload::UserInputRecalled {
            user_input_seq: 1,
            content: "first".into(),
        },
    )))
    .await;
    assert_eq!(pending_texts(&app, session), ["second"]);
}

#[tokio::test]
async fn recall_reports_when_the_engine_lane_is_already_empty() {
    let (startup_client, _startup) = recording_client();
    let mut app = App::new(startup_client).await.expect("test app");
    app.settle_lists().await;
    let (client, recorded, incoming) = live_recording_client();
    app.client = client;
    app.install_initial_runtime(runtime_snapshot(
        "1",
        Vec::new(),
        vec![model_descriptor()],
        vec![descriptor("primary", true)],
    ));
    let session = SessionId::new_v7();
    let run = run_id();
    app.selected = Some(session);
    app.store.sessions.insert(
        session,
        SessionState {
            active_run: Some(run),
            run_agent: Some(agent_id()),
            ..SessionState::default()
        },
    );
    assert!(app.store.apply_event(admitted(session, 1, run, "raced")));
    set_queue(
        &mut app,
        session,
        vec![queue_user(1, InputDelivery::Steer, "raced")],
    );
    app.recall_newest_pending();
    let id = wait_for_recorded_request(&recorded, "session.recall_input", 1).await;
    // A promotion raced the recall: the engine has nothing to withdraw.
    incoming
        .send(MessageFrame::Value(serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "outcome": "gone" }
        })))
        .expect("script empty recall response");
    let update = tokio::time::timeout(Duration::from_secs(2), app.rpc_updates_rx.recv())
        .await
        .expect("recall update timeout")
        .expect("recall update");
    app.handle_rpc_update(update);
    assert!(app.input.as_str().is_empty());
    assert!(app.status.contains("no longer pending"));
}

#[tokio::test]
async fn press_same_frame_as_overlay_arrival_hits_nothing_underneath() {
    let (mut app, session, run) = app_with_active_run().await;
    assert!(app.store.apply_event(admitted(session, 1, run, "first")));
    assert!(app.store.apply_event(admitted(session, 2, run, "second")));
    set_queue(
        &mut app,
        session,
        vec![
            queue_user(1, InputDelivery::Steer, "first"),
            queue_user(2, InputDelivery::Steer, "second"),
        ],
    );
    rendered_frame(&mut app, 80, 24);
    let hit = app.hit_map.queue_entries[0];
    // An approval arrives AFTER the frame was rendered: state knows the
    // panel, the hit map does not. A press landing where a queue entry
    // was must be swallowed by the panel's ownership, not leak through
    // to the recall action underneath.
    app.store
        .sessions
        .entry(session)
        .or_default()
        .approvals
        .push(approval(session));
    assert!(app.current_approval().is_some());
    let status_before = app.status.clone();
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        hit.rect.x,
        hit.rect.y,
    ))
    .await;
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        hit.rect.x,
        hit.rect.y,
    ))
    .await;
    assert_eq!(app.modal, Modal::None, "nothing underneath opened");
    assert_eq!(
        pending_texts(&app, session),
        ["first", "second"],
        "no recall fired underneath the panel"
    );
    assert_eq!(app.status, status_before, "no content action ran");
    assert!(
        app.current_approval().is_some(),
        "the approval was not answered either"
    );
    // Hover is state-owned the same way: no content target shows
    // through the not-yet-rendered panel.
    assert!(app.hover_target_at(hit.rect.x, hit.rect.y).is_none());
}

#[tokio::test]
async fn up_in_an_empty_composer_recalls_instead_of_moving_the_cursor() {
    let (startup_client, _startup) = recording_client();
    let mut app = App::new(startup_client).await.expect("test app");
    app.settle_lists().await;
    let (client, recorded, _incoming) = live_recording_client();
    app.client = client;
    app.install_initial_runtime(runtime_snapshot(
        "1",
        Vec::new(),
        vec![model_descriptor()],
        vec![descriptor("primary", true)],
    ));
    let session = SessionId::new_v7();
    let run = run_id();
    app.selected = Some(session);
    app.store.sessions.insert(
        session,
        SessionState {
            active_run: Some(run),
            run_agent: Some(agent_id()),
            ..SessionState::default()
        },
    );
    assert!(app.store.apply_event(admitted(session, 1, run, "pending")));
    set_queue(
        &mut app,
        session,
        vec![queue_user(1, InputDelivery::Steer, "pending")],
    );
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE))
        .await;
    wait_for_recorded_request(&recorded, "session.recall_input", 1).await;
    // With text in the composer, Up keeps its plain cursor semantics.
    app.input.set_buffer("draft".into());
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE))
        .await;
    assert_eq!(recorded_method_count(&recorded, "session.recall_input"), 1);
}

fn from_client(
    mut event: cookie_agent_protocol::StoredEvent,
    origin: &str,
) -> cookie_agent_protocol::StoredEvent {
    event.origin = Some(cookie_agent_protocol::EventOrigin::new(origin).unwrap());
    event
}

fn queued(session: SessionId, seq: u64, input: &str) -> cookie_agent_protocol::StoredEvent {
    cookie_agent_protocol::StoredEvent {
        run_id: None,
        ..event(
            session,
            seq,
            run_id(),
            EventPayload::UserInputQueued {
                content: input.into(),
                selection: cookie_agent_protocol::RunSelection {
                    agent: agent_id(),
                    model: cookie_agent_protocol::ModelSelection {
                        model: model_key(),
                        variant: None,
                    },
                    preset: None,
                    acp_runtime: None,
                },
                client_run_id: cookie_agent_protocol::ClientRunId::new(format!("queued-{seq}"))
                    .unwrap(),
            },
        )
    }
}

#[tokio::test]
async fn another_clients_inputs_show_their_author_recall_here_and_restore_only_there() {
    let (mut app, session, run) = app_with_active_run().await;
    let other = "client:tui-0192f3a45b6c7d8e9f00112233445566";
    assert!(app.store.apply_event(admitted(session, 1, run, "mine")));
    assert!(
        app.store
            .apply_event(from_client(admitted(session, 2, run, "theirs"), other))
    );
    let mut theirs = queue_user(2, InputDelivery::Steer, "theirs");
    theirs.origin = Some(cookie_agent_protocol::EventOrigin::new(other).unwrap());
    set_queue(
        &mut app,
        session,
        vec![queue_user(1, InputDelivery::Steer, "mine"), theirs],
    );
    let rendered = frame_rows(&mut app, 80, 24);
    let row = |text: &str| {
        rendered
            .iter()
            .find(|line| line.contains(text))
            .unwrap_or_else(|| panic!("{text}: {rendered:?}"))
            .clone()
    };
    // Another client's message names that client; this client's does not.
    assert!(row("theirs").contains("tui-0192f3"), "{rendered:?}");
    assert!(!row("mine").contains("tui-"), "{rendered:?}");
    // A click takes the foreign row back too; Up skips it for this
    // client's own input.
    assert_eq!(
        app.hit_map.queue_entries[1].action,
        QueueRowAction::TakeBack(2)
    );
    assert_eq!(app.newest_own_input_seq(), Some(1));
    // At run end each client gets back only what it wrote.
    app.handle_delivery(live_event(event(
        session,
        3,
        run,
        EventPayload::run_finished(cookie_agent_protocol::RunOutcome::Cancelled { reason: None }),
    )))
    .await;
    assert_eq!(app.input.as_str(), "mine");
}

#[tokio::test]
async fn a_failed_run_restores_only_its_authors_queued_inputs() {
    let (mut app, session, run) = app_with_active_run().await;
    assert!(app.store.apply_event(queued(session, 1, "queued mine")));
    assert!(app.store.apply_event(from_client(
        queued(session, 2, "queued theirs"),
        "client:tui-0192f3a45b6c7d8e9f00112233445566",
    )));
    assert!(app.store.apply_event(admitted(session, 3, run, "steered")));
    app.handle_delivery(live_event(event(
        session,
        4,
        run,
        EventPayload::run_finished(cookie_agent_protocol::RunOutcome::Failed {
            error: cookie_agent_protocol::SafeErrorMessage::new("boom").unwrap(),
            model_error: None,
            resolved_model: None,
        }),
    )))
    .await;
    assert!(app.store.sessions[&session].queued_inputs.is_empty());
    // Restored text keeps submission order across both lanes.
    assert_eq!(app.input.as_str(), "queued mine\nsteered");
}

#[tokio::test]
async fn alt_enter_queues_while_enter_steers_and_ctrl_enter_adds_a_line() {
    let (startup_client, _startup) = recording_client();
    let mut app = App::new(startup_client).await.expect("test app");
    app.settle_lists().await;
    let (client, recorded, _incoming) = live_recording_client();
    app.client = client;
    app.install_initial_runtime(runtime_snapshot(
        "1",
        Vec::new(),
        vec![model_descriptor()],
        vec![descriptor("primary", true)],
    ));
    let session = SessionId::new_v7();
    app.selected = Some(session);
    app.store.sessions.insert(
        session,
        SessionState {
            active_run: Some(run_id()),
            run_agent: Some(agent_id()),
            ..SessionState::default()
        },
    );
    app.input.set_buffer("line".into());
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL))
        .await;
    assert_eq!(app.input.as_str(), "line\n");
    app.input.set_buffer("later".into());
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT))
        .await;
    wait_for_recorded_request(&recorded, "session.submit_input", 1).await;
    let params = last_request_params(&recorded, "session.submit_input");
    assert_eq!(params["mode"], "queue");
    assert_eq!(
        params["content"],
        serde_json::json!([{ "type": "text", "text": "later" }])
    );
    app.input.set_buffer("now".into());
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    wait_for_recorded_request(&recorded, "session.submit_input", 2).await;
    let params = last_request_params(&recorded, "session.submit_input");
    assert_eq!(params["mode"], "steer");
    assert_eq!(
        params["content"],
        serde_json::json!([{ "type": "text", "text": "now" }])
    );
}

#[tokio::test]
async fn strip_entries_resolve_the_hover() {
    let (mut app, session, run) = app_with_active_run().await;
    assert!(app.store.apply_event(admitted(session, 1, run, "first")));
    assert!(app.store.apply_event(admitted(session, 2, run, "second")));
    set_queue(
        &mut app,
        session,
        vec![
            queue_user(1, InputDelivery::Steer, "first"),
            queue_user(2, InputDelivery::Steer, "second"),
        ],
    );
    rendered_frame(&mut app, 80, 24);
    let second = app.hit_map.queue_entries[1].rect;
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: second.x,
        row: second.y,
        modifiers: KeyModifiers::NONE,
    })
    .await;
    assert_eq!(app.hover, Some(PointerTarget::QueueEntry(1)));
}

#[test]
fn queue_strip_reclaims_conversation_rows_and_keeps_the_composer_pinned() {
    let area = Rect::new(0, 0, 80, 24);
    let plain = terminal_layout_with_tree_rows(area, 3, 0, false, false, 1);
    let queued = terminal_layout_with_tree_rows(area, 3, 5, false, false, 1);
    assert_eq!(queued.queue.height, 5);
    assert_eq!(plain.conversation.height - queued.conversation.height, 5);
    // Composer, bar, and the agent panel never move.
    assert_eq!(queued.input, plain.input);
    assert_eq!(queued.bar, plain.bar);
    assert_eq!(queued.agent, plain.agent);
    // The strip sits flush between conversation and composer.
    assert_eq!(
        queued.queue.y,
        queued.conversation.y + queued.conversation.height
    );
    assert_eq!(queued.queue.y + queued.queue.height, queued.input.y);
    // On a cramped terminal the strip shrinks away rather than taking
    // the conversation's last row.
    let tiny = terminal_layout_with_tree_rows(Rect::new(0, 0, 20, 8), 20, 5, false, false, 1);
    assert!(tiny.conversation.height >= 1);
    assert!(tiny.queue.height < 5);
    // Zero demand reserves nothing.
    assert_eq!(plain.queue.height, 0);
}

#[tokio::test]
async fn queue_strip_is_hidden_when_empty_and_folds_overflow_into_more_row() {
    let (mut app, session, run) = app_with_active_run().await;
    // Empty lane: no rows reserved, no title anywhere in the frame.
    assert_eq!(app.queue_strip_height(), 0);
    let frame = rendered_frame(&mut app, 80, 24);
    assert!(!frame.contains("Pending"));
    // Five entries render the capped three text rows: two entries and
    // the folded overflow count.
    let _ = run;
    set_queue(
        &mut app,
        session,
        (1..=5)
            .map(|index| queue_user(index, InputDelivery::Steer, &format!("message {index}")))
            .collect(),
    );
    assert_eq!(app.queue_strip_height(), 5);
    let frame = rendered_frame(&mut app, 80, 24);
    assert!(frame.contains("Pending"));
    assert!(frame.contains("message 1"));
    assert!(frame.contains("message 2"));
    assert!(!frame.contains("message 3"));
    assert!(frame.contains("+3"));
    assert!(app.hit_map.queue_more.is_some());
    assert!(!frame.contains("message 5"));
}

#[tokio::test]
async fn queue_strip_ellipsizes_long_messages_and_flattens_newlines() {
    let (mut app, session, run) = app_with_active_run().await;
    let _ = run;
    set_queue(
        &mut app,
        session,
        vec![
            queue_user(1, InputDelivery::Steer, &"x".repeat(200)),
            queue_user(2, InputDelivery::Steer, "first\nsecond line"),
        ],
    );
    let frame = rendered_frame(&mut app, 60, 24);
    // The overlong entry truncates with an ellipsis…
    assert!(frame.contains('…'));
    // …and the multiline entry renders flattened onto one row.
    assert!(frame.contains("first second line"));
    // Two entries keep the strip at two text rows plus borders.
    assert_eq!(app.queue_strip_height(), 4);
}

#[test]
fn ellipsize_single_line_flattens_and_truncates_grapheme_safely() {
    assert_eq!(ellipsize_single_line("a\nb  c", 80), "a b c");
    assert_eq!(ellipsize_single_line("short", 80), "short");
    let truncated = ellipsize_single_line(&"東京タワー".repeat(10), 10);
    assert!(truncated.ends_with('…'));
    assert!(UnicodeWidthStr::width(truncated.as_str()) <= 10);
    // Width zero still emits the ellipsis marker only.
    assert_eq!(ellipsize_single_line("abc", 0), "…");
}

#[tokio::test]
async fn goal_bar_opens_details_by_mouse_and_keyboard_without_touching_draft() {
    let (mut app, session, _) = app_with_active_run().await;
    app.store.sessions.get_mut(&session).unwrap().goal = Some(test_goal(
        GoalStatus::Active,
        vec![goal_item(
            "Verify the persistent goal bar",
            GoalRequirementStatus::Pending,
        )],
    ));
    app.input.set_buffer("draft remains intact".into());
    rendered_frame(&mut app, 80, 24);
    let (description, _) = app
        .hit_map
        .goal_actions
        .iter()
        .find(|(_, action)| *action == crate::ui::app::GoalBarAction::Details)
        .copied()
        .expect("description hit");
    assert_eq!(
        app.hover_target_at(description.x, description.y),
        Some(PointerTarget::GoalAction(
            crate::ui::app::GoalBarAction::Details
        ))
    );
    app.handle_click(description.x, description.y).await;
    assert_eq!(app.modal, Modal::GoalDetail);
    let frame = rendered_frame(&mut app, 80, 24);
    assert!(frame.contains("Verify the persistent goal bar"), "{frame}");
    let close = app.hit_map.goal_close.expect("close goal details");
    assert_eq!(
        app.hover_target_at(close.x, close.y),
        Some(PointerTarget::GoalClose)
    );
    app.handle_click(close.x, close.y).await;
    assert_eq!(app.modal, Modal::None);
    app.handle_key(KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE))
        .await;
    assert_eq!(app.goal_focus, Some(crate::ui::app::GoalBarAction::Details));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert_eq!(app.modal, Modal::GoalDetail);
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        .await;
    assert_eq!(app.modal, Modal::None);
    assert_eq!(app.input.as_str(), "draft remains intact");
}

#[tokio::test]
async fn goal_bar_and_waiting_queue_coexist_without_blank_rows_when_hidden() {
    let (mut app, session, run) = app_with_active_run().await;
    let goal = test_goal(
        GoalStatus::Paused,
        vec![goal_item(
            "Queued verification",
            GoalRequirementStatus::Pending,
        )],
    );
    app.store.sessions.get_mut(&session).unwrap().goal = Some(goal);
    let _ = run;
    set_queue(
        &mut app,
        session,
        vec![queue_user(1, InputDelivery::Steer, "waiting user message")],
    );
    app.input.set_buffer("USER DRAFT".into());
    for (width, height) in [
        (1, 8),
        (3, 8),
        (7, 9),
        (8, 10),
        (20, 18),
        (40, 24),
        (80, 24),
    ] {
        let frame = rendered_frame(&mut app, width, height);
        let input_rect = app.hit_map.input.expect("composer").rect;
        for (rect, _) in &app.hit_map.goal_actions {
            assert_eq!(rect.height, 1);
            assert_eq!(rect.bottom(), input_rect.y);
            assert!(rect.right() <= width);
        }
        for hit in &app.hit_map.queue_entries {
            assert!(hit.rect.bottom() <= input_rect.y.saturating_sub(1));
        }
        if width >= 40 {
            assert!(frame.contains("waiting user message"), "{frame}");
            assert!(frame.contains("USER DRAFT"), "{frame}");
            assert_eq!(
                app.hit_map
                    .goal_actions
                    .iter()
                    .map(|(_, action)| *action)
                    .collect::<Vec<_>>(),
                [
                    GoalBarAction::Details,
                    GoalBarAction::Resume,
                    GoalBarAction::Cancel
                ],
            );
        }
    }
    app.store.sessions.get_mut(&session).unwrap().goal = None;
    set_queue(&mut app, session, Vec::new());
    rendered_frame(&mut app, 80, 24);
    assert!(app.hit_map.goal_actions.is_empty());
    assert!(app.hit_map.queue_entries.is_empty());
    assert_eq!(app.queue_strip_height(), 0);
    let layout = terminal_layout_with_tree_rows(
        Rect::new(0, 0, 80, 24),
        app.tree_entries().len(),
        0,
        false,
        false,
        1,
    );
    assert_eq!(layout.goal.height, 0);
    assert_eq!(layout.queue.bottom(), layout.input.y);
}

/// An app watching a running session whose RPCs `recorded` captures and
/// `incoming` answers.
async fn live_queue_app() -> (
    App,
    SessionId,
    std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    tokio::sync::mpsc::UnboundedSender<MessageFrame>,
) {
    let (startup_client, _startup) = recording_client();
    let mut app = App::new(startup_client).await.expect("test app");
    app.settle_lists().await;
    let (client, recorded, incoming) = live_recording_client();
    app.client = client;
    app.install_initial_runtime(runtime_snapshot(
        "1",
        Vec::new(),
        vec![model_descriptor()],
        vec![descriptor("primary", true)],
    ));
    let session = SessionId::new_v7();
    app.selected = Some(session);
    app.store.sessions.insert(
        session,
        SessionState {
            active_run: Some(run_id()),
            run_agent: Some(agent_id()),
            ..SessionState::default()
        },
    );
    (app, session, recorded, incoming)
}

/// Answers the request `id` with `result` and handles the update it causes.
async fn answer(
    app: &mut App,
    incoming: &tokio::sync::mpsc::UnboundedSender<MessageFrame>,
    id: i64,
    result: serde_json::Value,
) {
    incoming
        .send(MessageFrame::Value(serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        })))
        .expect("script response");
    let update = tokio::time::timeout(Duration::from_secs(2), app.rpc_updates_rx.recv())
        .await
        .expect("update timeout")
        .expect("update");
    app.handle_rpc_update(update);
}

#[tokio::test]
async fn the_strip_draws_the_sessions_queue_in_its_order() {
    let (mut app, session, run) = app_with_active_run().await;
    // Events alone draw nothing: the strip is the metadata's queue.
    assert!(
        app.store
            .apply_event(admitted(session, 1, run, "folded only"))
    );
    assert_eq!(app.queue_strip_height(), 0);
    let queue = vec![
        queue_producer(QueueItemKind::SubagentReport, "report from parity sweep"),
        queue_user(1, InputDelivery::Steer, "steered first"),
        queue_producer(QueueItemKind::BackgroundResult, "bash job_7f3c finished"),
    ];
    set_queue(&mut app, session, queue.clone());
    let rendered = rendered_frame(&mut app, 100, 24);
    let at = |text: &str| {
        rendered
            .find(text)
            .unwrap_or_else(|| panic!("{text}: {rendered}"))
    };
    assert!(at("report from parity sweep") < at("steered first"));
    assert!(at("steered first") < at("bash job_7f3c finished"));
    assert!(!rendered.contains("folded only"));
    assert_eq!(
        app.hit_map
            .queue_entries
            .iter()
            .map(|hit| hit.action)
            .collect::<Vec<_>>(),
        [
            QueueRowAction::Open(queue[0].message.unwrap()),
            QueueRowAction::TakeBack(1),
            QueueRowAction::Open(queue[2].message.unwrap()),
        ]
    );

    // A `sessions.changed` upsert replaces the rows.
    let mut meta = app
        .selected_session_meta()
        .cloned()
        .expect("listed session");
    meta.queue = vec![queue_user(7, InputDelivery::Queue, "queued later")];
    app.apply_sessions_change(
        cookie_agent_protocol::SessionsChangedNotification::Upserted {
            session: Box::new(meta),
        },
    )
    .await;
    let rendered = rendered_frame(&mut app, 100, 24);
    assert!(rendered.contains("queued later"), "{rendered}");
    assert!(!rendered.contains("report from parity sweep"), "{rendered}");
    assert_eq!(app.queue_strip_height(), 3);
}

#[tokio::test]
async fn a_producer_row_opens_its_whole_message_and_a_user_row_takes_back() {
    let (mut app, session, recorded, incoming) = live_queue_app().await;
    let report = queue_producer(QueueItemKind::SubagentReport, "report from parity sweep");
    let message = report.message.unwrap();
    set_queue(
        &mut app,
        session,
        vec![report, queue_user(4, InputDelivery::Queue, "take me back")],
    );
    app.input.set_buffer("draft stays".into());
    rendered_frame(&mut app, 100, 24);
    let open = app.hit_map.queue_entries[0];
    assert_eq!(
        app.hover_target_at(open.rect.x, open.rect.y),
        Some(PointerTarget::QueueEntry(0))
    );
    app.handle_click(open.rect.x, open.rect.y).await;
    assert_eq!(app.modal, Modal::GoalDetail);
    let id = wait_for_recorded_request(&recorded, "session.queue.read", 1).await;
    assert_eq!(
        last_request_params(&recorded, "session.queue.read"),
        serde_json::json!({ "session": session, "message": message })
    );
    answer(
        &mut app,
        &incoming,
        id,
        serde_json::json!({
            "outcome": "read",
            "title": "report from parity sweep",
            "content": [{ "type": "text", "text": "the whole report\nits second line" }],
        }),
    )
    .await;
    let rendered = rendered_frame(&mut app, 100, 24);
    assert!(rendered.contains("its second line"), "{rendered}");
    // Reading changes nothing else.
    assert_eq!(app.input.as_str(), "draft stays");
    assert_eq!(recorded_method_count(&recorded, "session.recall_input"), 0);
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        .await;
    assert_eq!(app.modal, Modal::None);

    // A message a run took meanwhile closes the panel.
    rendered_frame(&mut app, 100, 24);
    let open = app.hit_map.queue_entries[0];
    app.handle_click(open.rect.x, open.rect.y).await;
    let id = wait_for_recorded_request(&recorded, "session.queue.read", 2).await;
    answer(
        &mut app,
        &incoming,
        id,
        serde_json::json!({ "outcome": "gone" }),
    )
    .await;
    assert_eq!(app.modal, Modal::None);

    // The user's row goes back into the composer.
    rendered_frame(&mut app, 100, 24);
    let take = app.hit_map.queue_entries[1];
    app.handle_click(take.rect.x, take.rect.y).await;
    wait_for_recorded_request(&recorded, "session.recall_input", 1).await;
    assert_eq!(
        last_request_params(&recorded, "session.recall_input"),
        serde_json::json!({ "session": session, "seq": 4 })
    );
    assert_eq!(recorded_method_count(&recorded, "session.queue.read"), 2);
}

/// *Send now* on a message of the user's queued behind the run takes it
/// back and sends it again as a steer.
#[tokio::test]
async fn send_now_steers_a_queued_message_in() {
    let (mut app, session, recorded, incoming) = live_queue_app().await;
    set_queue(
        &mut app,
        session,
        vec![
            queue_user(3, InputDelivery::Steer, "steered"),
            queue_user(4, InputDelivery::Queue, "queued"),
        ],
    );
    rendered_frame(&mut app, 100, 24);
    // Only the queued row offers it.
    let controls = app
        .hit_map
        .queue_controls
        .iter()
        .map(|hit| (hit.index, hit.control))
        .collect::<Vec<_>>();
    assert_eq!(controls, [(1, QueueControl::SendNow(4))]);
    let send = app.hit_map.queue_controls[0].rect;
    assert_eq!(
        app.hover_target_at(send.x, send.y),
        Some(PointerTarget::QueueControl(1))
    );
    app.handle_click(send.x, send.y).await;
    let id = wait_for_recorded_request(&recorded, "session.recall_input", 1).await;
    assert_eq!(
        last_request_params(&recorded, "session.recall_input"),
        serde_json::json!({ "session": session, "seq": 4 })
    );
    answer(
        &mut app,
        &incoming,
        id,
        serde_json::json!({ "outcome": "recalled", "content": [{ "type": "text", "text": "queued" }] }),
    )
    .await;
    wait_for_recorded_request(&recorded, "session.submit_input", 1).await;
    let params = last_request_params(&recorded, "session.submit_input");
    assert_eq!(params["mode"], "steer", "{params}");
    assert_eq!(params["session"], serde_json::json!(session), "{params}");
    // The composer keeps what the user typed: the message went out.
    assert_eq!(app.input.as_str(), "");
}

#[tokio::test]
async fn only_the_restart_notice_offers_dismiss() {
    let (mut app, session, recorded, _incoming) = live_queue_app().await;
    let notice = queue_producer(QueueItemKind::RestartNotice, "Daemon restarted");
    let message = notice.message.unwrap();
    set_queue(
        &mut app,
        session,
        vec![
            notice,
            queue_producer(QueueItemKind::SubagentReport, "a report"),
            queue_user(3, InputDelivery::Queue, "mine"),
        ],
    );
    rendered_frame(&mut app, 100, 24);
    // The queued message of the user's offers *send now* instead.
    assert_eq!(
        app.hit_map
            .queue_controls
            .iter()
            .map(|hit| (hit.index, hit.control))
            .collect::<Vec<_>>(),
        [
            (0, QueueControl::Dismiss(message)),
            (2, QueueControl::SendNow(3))
        ]
    );
    // The notice opens like any producer's message, and dismisses.
    assert_eq!(
        app.hit_map.queue_entries[0].action,
        QueueRowAction::Open(message)
    );
    let dismiss = app.hit_map.queue_controls[0].rect;
    assert_eq!(
        app.hover_target_at(dismiss.x, dismiss.y),
        Some(PointerTarget::QueueControl(0))
    );
    app.handle_click(dismiss.x, dismiss.y).await;
    wait_for_recorded_request(&recorded, "session.queue.dismiss", 1).await;
    assert_eq!(
        last_request_params(&recorded, "session.queue.dismiss"),
        serde_json::json!({ "session": session, "message": message })
    );
    assert_eq!(recorded_method_count(&recorded, "session.queue.read"), 0);

    // In the panel, the other rows refuse it.
    app.open_queue_panel();
    rendered_frame(&mut app, 100, 24);
    assert_eq!(
        app.hit_map
            .queue_panel_controls
            .iter()
            .map(|hit| hit.index)
            .collect::<Vec<_>>(),
        [0, 2]
    );
    for _ in 0..2 {
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))
            .await;
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE))
            .await;
    }
    settle_recording().await;
    assert_eq!(recorded_method_count(&recorded, "session.queue.dismiss"), 1);
}

#[tokio::test]
async fn more_opens_a_panel_of_every_waiting_item_with_the_same_actions() {
    let (mut app, session, recorded, _incoming) = live_queue_app().await;
    let notice = queue_producer(QueueItemKind::RestartNotice, "Daemon restarted");
    let report = queue_producer(QueueItemKind::SubagentReport, "a subagent report");
    let report_message = report.message.unwrap();
    let queue = vec![
        notice,
        report,
        queue_user(3, InputDelivery::Steer, "steered message"),
        queue_producer(QueueItemKind::BackgroundResult, "a background result"),
        queue_user(5, InputDelivery::Queue, "queued message"),
    ];
    set_queue(&mut app, session, queue.clone());
    let strip = rendered_frame(&mut app, 100, 30);
    assert!(!strip.contains("queued message"), "{strip}");
    let more = app.hit_map.queue_more.expect("+N more");
    assert_eq!(
        app.hover_target_at(more.x, more.y),
        Some(PointerTarget::QueueMore)
    );
    app.handle_click(more.x, more.y).await;
    assert_eq!(app.modal, Modal::Queue);
    let panel = rendered_frame(&mut app, 100, 30);
    for item in &queue {
        assert!(panel.contains(&item.title), "{}: {panel}", item.title);
    }
    assert_eq!(
        app.hit_map
            .queue_panel_rows
            .iter()
            .map(|hit| hit.index)
            .collect::<Vec<_>>(),
        [0, 1, 2, 3, 4]
    );
    // A user's row goes back into the composer and closes the panel.
    let queued = app.hit_map.queue_panel_rows[4].rect;
    assert_eq!(
        app.hover_target_at(queued.x, queued.y),
        Some(PointerTarget::QueuePanelRow(4))
    );
    app.handle_click(queued.x, queued.y).await;
    wait_for_recorded_request(&recorded, "session.recall_input", 1).await;
    assert_eq!(
        last_request_params(&recorded, "session.recall_input")["seq"],
        5
    );
    assert_eq!(app.modal, Modal::None);
    // Enter on a producer's row opens it whole.
    app.open_queue_panel();
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))
        .await;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert_eq!(app.modal, Modal::GoalDetail);
    wait_for_recorded_request(&recorded, "session.queue.read", 1).await;
    assert_eq!(
        last_request_params(&recorded, "session.queue.read")["message"],
        serde_json::json!(report_message)
    );
    // `/queue` opens the same panel; with nothing waiting it stays shut.
    app.modal = Modal::None;
    run_palette_command(&mut app, "queue").await;
    assert_eq!(app.modal, Modal::Queue);
    set_queue(&mut app, session, Vec::new());
    rendered_frame(&mut app, 100, 30);
    assert_eq!(app.modal, Modal::None);
}

#[tokio::test]
async fn a_delayed_item_says_when_its_run_starts() {
    let (mut app, session, _run) = app_with_active_run().await;
    let plain = queue_producer(QueueItemKind::Cron, "nightly report");
    let mut delayed = plain.clone();
    delayed.delayed_until = Some(jiff::Timestamp::now() + jiff::SignedDuration::from_secs(90));
    let row = |app: &mut App| {
        let rendered = frame_rows(app, 100, 24);
        rendered
            .iter()
            .find(|line| line.contains("nightly report"))
            .unwrap_or_else(|| panic!("{rendered:?}"))
            .trim_end_matches(['│', ' '])
            .to_owned()
    };
    set_queue(&mut app, session, vec![plain]);
    let without = row(&mut app);
    let clock = app.queue_clock_label();
    set_queue(&mut app, session, vec![delayed]);
    let with = row(&mut app);
    assert!(with.len() > without.len(), "{without:?} / {with:?}");
    // The countdown is part of what redraws with the clock.
    assert_ne!(app.queue_clock_label(), clock);
}

/// A root whose agent is gone has a button that opens the agent picker, as
/// Enter in an empty composer does; a subagent whose agent is gone has none,
/// and Enter opens nothing (`docs/site/specs/session-setup.md` section 7).
#[tokio::test]
async fn a_missing_agent_opens_the_agent_picker_for_a_root_and_nothing_for_a_subagent() {
    use cookie_agent_protocol::{AgentId, HeldReason, Open};

    let (mut app, session, _run) = app_with_active_run().await;
    app.store
        .sessions
        .get_mut(&session)
        .expect("session")
        .active_run = None;
    // The daemon derives the hold and logs nothing: the listing says it.
    let missing = Some(Open::Known(HeldReason::AgentMissing {
        agent: AgentId::new("reviewer").unwrap(),
    }));
    app.sessions.retain(|meta| meta.session_id != session);
    app.sessions.push(SessionMeta {
        held: missing.clone(),
        ..titled_meta(session, "root", 1)
    });
    let rendered = rendered_frame(&mut app, 100, 24);
    let banner = app.held_banner_text().expect("a banner");
    assert!(banner.contains("`reviewer`"));
    assert!(rendered.contains(&banner), "{rendered}");
    assert!(app.hit_map.held_resume.is_some());
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert_eq!(app.modal, Modal::Agents);

    app.modal = Modal::None;
    app.sessions.retain(|meta| meta.session_id != session);
    app.sessions.push(SessionMeta {
        origin: cookie_agent_protocol::SessionOrigin::Delegated {
            root_session_id: SessionId::new_v7(),
            parent_session_id: SessionId::new_v7(),
            parent_run_id: RunId::new_v7(),
            parent_tool_call_id: ToolCallId::new_v7(),
            invocation_id: cookie_agent_protocol::InvocationId::new_v7(),
            depth: 1,
        },
        held: missing,
        ..titled_meta(session, "child", 1)
    });
    rendered_frame(&mut app, 100, 24);
    assert_ne!(app.held_banner_text(), Some(banner));
    assert!(app.hit_map.held_resume.is_none());
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert_eq!(app.modal, Modal::None);
}

#[tokio::test]
async fn a_restart_hold_says_why_and_marks_the_session_apart_from_a_pause() {
    use cookie_agent_client_state::queue_box::held_banner;
    use cookie_agent_protocol::{HeldReason, Open, RestartHow, SessionStatus};

    let (mut app, session, _run) = app_with_active_run().await;
    let restarted = Open::Known(HeldReason::Restarted {
        how: RestartHow::Crash,
        background_calls: 2,
        subagents: 1,
    });
    let stopped = Open::Known(HeldReason::Stopped {});
    {
        let state = app.store.sessions.get_mut(&session).expect("session");
        state.active_run = None;
        state.held = Some(restarted.clone());
    }
    set_queue(
        &mut app,
        session,
        vec![queue_producer(
            QueueItemKind::RestartNotice,
            "Daemon restarted",
        )],
    );
    let rendered = rendered_frame(&mut app, 100, 24);
    // The banner says why, the restart's own reason.
    assert_eq!(app.held_banner_text(), Some(held_banner(&restarted, false)));
    assert_ne!(held_banner(&restarted, false), held_banner(&stopped, false));
    assert!(
        rendered.contains(&held_banner(&restarted, false)),
        "{rendered}"
    );
    assert!(app.hit_map.held_resume.is_some());
    // The notice waits in the strip below it, dismissable.
    assert_eq!(app.hit_map.queue_controls.len(), 1);

    // The session list: a normal session, a paused one, one a restart
    // interrupted, and the listing's guess before adoption.
    let normal = titled_meta(SessionId::new_v7(), "normal", 1);
    let paused = SessionMeta {
        held: Some(stopped),
        ..titled_meta(SessionId::new_v7(), "paused", 1)
    };
    let adopted = SessionMeta {
        held: Some(restarted),
        ..titled_meta(SessionId::new_v7(), "adopted", 1)
    };
    let guessed = SessionMeta {
        status: SessionStatus::Interrupted,
        held: Some(Open::Known(HeldReason::Restarted {
            how: RestartHow::Unknown,
            background_calls: 0,
            subagents: 0,
        })),
        ..titled_meta(SessionId::new_v7(), "guessed", 1)
    };
    let metas = [&normal, &paused, &adopted, &guessed];
    let rows = crate::ui::pickers::session_search_rows(
        metas,
        None,
        "",
        jiff::Timestamp::now(),
        &jiff::tz::TimeZone::UTC,
        None,
        &[],
    );
    let row = |meta: &SessionMeta| {
        rows.iter()
            .find_map(|row| match row {
                crate::ui::pickers::SessionSearchRow::Session {
                    session_id,
                    label,
                    interrupted,
                    ..
                } if *session_id == meta.session_id => Some((label.clone(), interrupted.clone())),
                _ => None,
            })
            .expect("row")
    };
    for interrupted in [&adopted, &guessed] {
        let (label, mark) = row(interrupted);
        let mark = mark.expect("an interrupted mark");
        assert_eq!(&label[mark], crate::ui::app::INTERRUPTED_MARK);
    }
    for other in [&normal, &paused] {
        let (label, mark) = row(other);
        assert!(mark.is_none());
        assert!(!label.contains(crate::ui::app::INTERRUPTED_MARK), "{label}");
    }
    assert_ne!(
        crate::ui::pickers::activity_marker(&paused),
        crate::ui::pickers::activity_marker(&guessed)
    );
    assert!(!crate::ui::pickers::activity_marker(&paused).is_empty());
    // Interrupted sessions sort with the sessions at work, as held ones do.
    for meta in [&paused, &adopted, &guessed] {
        assert!(cookie_agent_client_state::rows::session_is_active(meta));
    }
    assert!(!cookie_agent_client_state::rows::session_is_active(&normal));
}
