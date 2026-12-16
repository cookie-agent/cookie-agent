use crate::ui::transcript::*;

use cookie_agent_protocol::{
    AttemptId, EventPayload, GoalId, ProducerMessageId, RunId, SafeDisplayText, SafeErrorMessage,
    SessionId, Sha256Digest, StoredEvent, ToolCallId, TransientEvent,
};

use jiff::Timestamp;

use crate::markdown::PlainHighlighter;

use crate::state::{AssistantChild, SessionState, StateStore};

use super::support::*;

#[test]
fn checkpoint_mid_run_splits_the_assistant_block_below_the_marker() {
    let session = SessionId::new_v7();
    let run = run_id();
    let before = AttemptId::new_v7();
    let after = AttemptId::new_v7();
    let before_call = ToolCallId::new_v7();
    let after_call = ToolCallId::new_v7();
    let mut store = StateStore::default();
    let events = checkpoint_mid_run_events(session, run, before, after, before_call, after_call);
    for event in events {
        assert!(store.apply_event(event));
    }
    let state = &store.sessions[&session];
    // The marker sits at its true position: the run's pre-compaction block
    // above it, everything emitted after it in a fresh block below.
    assert_eq!(
        transcript_shape(state),
        [
            "assistant[thinking:pondering the pre-flight plan,text:answer before the checkpoint,tool]",
            "compaction:8",
            "assistant[text:answer after the checkpoint,thinking:pondering the post-flight plan,tool]",
        ]
    );
    let assistants = assistant_items(state);
    assert_eq!(
        assistants.len(),
        2,
        "the checkpoint ends the run's first block"
    );
    assert!(children_has_tool(assistants[0], before_call));
    assert!(!children_has_tool(assistants[1], before_call));
    assert!(children_has_tool(assistants[1], after_call));
    // Rendered order agrees with the projection order, segment by segment.
    let mut expanded = HashSet::from([BlockId::Compaction(8)]);
    expand_thinking(state, &mut expanded);
    let rendered = snapshot_lines(&transcript_layout(state, Some(&expanded), 100).lines);
    let position = |needle: &str| {
        rendered
            .lines()
            .position(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("missing {needle:?} in\n{rendered}"))
    };
    let marker = position("context compacted");
    assert!(
        position("pondering the pre-flight plan") < position("answer before the checkpoint"),
        "{rendered}"
    );
    assert!(
        position("answer before the checkpoint") < marker,
        "{rendered}"
    );
    assert!(
        position("pre-call") < marker,
        "the pre-compaction tool row renders inside its own segment"
    );
    assert!(
        marker < position("answer after the checkpoint"),
        "{rendered}"
    );
    assert!(
        position("answer after the checkpoint") < position("pondering the post-flight plan"),
        "{rendered}"
    );
    assert!(
        position("pondering the post-flight plan") < position("post-call"),
        "the post-compaction tool row renders below the marker in its own segment"
    );
}

#[test]
fn checkpoint_mid_run_split_survives_replay_rebuild() {
    let session = SessionId::new_v7();
    let run = run_id();
    let before = AttemptId::new_v7();
    let after = AttemptId::new_v7();
    let before_call = ToolCallId::new_v7();
    let after_call = ToolCallId::new_v7();
    let events = checkpoint_mid_run_events(session, run, before, after, before_call, after_call);
    let mut live = StateStore::default();
    for event in &events {
        assert!(live.apply_event(event.clone()));
    }
    let mut rebuilt = StateStore::default();
    assert!(rebuilt.rebuild_session(session, 0, events));
    assert_eq!(
        transcript_shape(&live.sessions[&session]),
        [
            "assistant[thinking:pondering the pre-flight plan,text:answer before the checkpoint,tool]",
            "compaction:8",
            "assistant[text:answer after the checkpoint,thinking:pondering the post-flight plan,tool]",
        ]
    );
    assert_eq!(
        transcript_shape(&rebuilt.sessions[&session]),
        transcript_shape(&live.sessions[&session]),
        "a rebuilt projection splits the run at the checkpoint too"
    );
}

#[test]
fn checkpoint_after_a_pruned_abandoned_attempt_leaves_no_empty_block() {
    for warned in [false, true] {
        let session = SessionId::new_v7();
        let run = run_id();
        let first = AttemptId::new_v7();
        let retry = AttemptId::new_v7();
        let events = checkpoint_recovery_events(session, run, first, retry, warned);
        let marker = if warned {
            "compaction:6"
        } else {
            "compaction:5"
        };
        let mut store = StateStore::default();
        for event in events {
            assert!(store.apply_event(event));
        }
        let state = &store.sessions[&session];
        assert_eq!(
            transcript_shape(state),
            [marker, "assistant[text:recovered answer]"],
            "the checkpoint consumes the split of the emptied block (warned: {warned})"
        );
        let rendered = snapshot_lines(&transcript_layout(state, None, 100).lines);
        assert_eq!(
            rendered
                .lines()
                .filter(|line| line.starts_with("╭─ primary •"))
                .count(),
            1,
            "no empty assistant header survives around the marker (warned: {warned}):\n{rendered}"
        );
    }
}

#[test]
fn same_model_retry_after_abandonment_prunes_partials_without_marker() {
    let session = SessionId::new_v7();
    let run = run_id();
    let first = AttemptId::new_v7();
    let second = AttemptId::new_v7();
    let mut store = StateStore::default();
    for event in [
        attempt_started(session, 1, run, first, None),
        text_delta(session, 2, run, first, "partial"),
        event(
            session,
            3,
            run,
            EventPayload::AttemptAbandoned {
                attempt_id: first,
                model_error: None,
            },
        ),
        attempt_started(session, 4, run, second, None),
        text_delta(session, 5, run, second, "final"),
    ] {
        assert!(store.apply_event(event));
    }
    let state = &store.sessions[&session];
    let assistants = state
        .transcript
        .iter()
        .filter_map(|item| match item {
            TranscriptItem::Assistant { children, .. } => Some(children),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(assistants.len(), 1);
    assert!(matches!(
        assistants[0].as_slice(),
        [AssistantChild::Text { markdown, .. }] if markdown.as_str() == "final"
    ));
}

#[test]
fn model_change_inserts_marker_and_keeps_first_header() {
    let session = SessionId::new_v7();
    let run = run_id();
    let base = AttemptId::new_v7();
    let high = AttemptId::new_v7();
    let mut store = StateStore::default();
    for event in [
        session_created(session, 1),
        attempt_started(session, 2, run, base, None),
        turn_committed(
            session,
            3,
            run,
            base,
            1,
            vec![text_part("base answer")],
            Vec::new(),
            None,
        ),
        attempt_started(session, 4, run, high, Some("high")),
        turn_committed(
            session,
            5,
            run,
            high,
            2,
            vec![text_part("high answer")],
            Vec::new(),
            Some("high"),
        ),
    ] {
        assert!(store.apply_event(event));
    }
    let state = &store.sessions[&session];
    let rendered = transcript_layout(state, None, 60)
        .lines
        .iter()
        .map(|line| line.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        rendered
            .lines()
            .filter(|line| line
                .trim_end()
                .ends_with("primary • gateway/arbitrary-model"))
            .count(),
        1
    );
    assert_eq!(
        rendered
            .matches("├─ now using gateway/arbitrary-model • high")
            .count(),
        1
    );
    let assistant = state
        .transcript
        .iter()
        .find_map(|item| match item {
            TranscriptItem::Assistant {
                attribution,
                children,
                ..
            } => Some((attribution, children)),
            _ => None,
        })
        .expect("assistant");
    assert_eq!(assistant.0.variant_label(), "base");
    assert!(matches!(
        assistant.1.as_slice(),
        [
            AssistantChild::Text { markdown: first, .. },
            AssistantChild::Attribution { resolved_model },
            AssistantChild::Text { markdown: second, .. },
        ] if first.as_str() == "base answer"
            && resolved_model.selection.variant.as_ref().is_some_and(|variant| variant.as_str() == "high")
            && second.as_str() == "high answer"
    ));
}

#[test]
fn fallback_rows_sit_between_the_abandoned_block_and_the_fallback_block() {
    // With and without a committed turn in the failing model's block: the
    // abandonment and fallback rows land where they happened, and the
    // fallback model's output opens its own block below them instead of
    // continuing the block above behind a `now using` marker.
    for committed_first in [true, false] {
        let session = SessionId::new_v7();
        let run = run_id();
        let first = AttemptId::new_v7();
        let failing = AttemptId::new_v7();
        let fallback = AttemptId::new_v7();
        let error: cookie_agent_protocol::ModelErrorSummary =
            serde_json::from_value(serde_json::json!({
                "kind": "invalid_response",
                "message": "Chat cache-write token usage is invalid",
                "retryable": false,
                "stage": "stream_event",
                "http_status": null,
                "bytes_received": 10362,
                "vendor_code": null,
                "request_id": null,
                "retry_after_ms": null,
            }))
            .expect("model error summary");
        let mut events = vec![session_created(session, 1)];
        if committed_first {
            events.extend([
                attempt_started(session, 2, run, first, None),
                turn_committed(
                    session,
                    3,
                    run,
                    first,
                    1,
                    vec![text_part("first answer")],
                    Vec::new(),
                    None,
                ),
            ]);
        }
        events.extend([
            attempt_started(session, 4, run, failing, None),
            text_delta(session, 5, run, failing, "discarded partial"),
            event(
                session,
                6,
                run,
                EventPayload::AttemptAbandoned {
                    attempt_id: failing,
                    model_error: Some(error.clone()),
                },
            ),
            event(
                session,
                7,
                run,
                EventPayload::ModelFallback {
                    from: resolved_model(None),
                    to: resolved_model(Some("high")),
                    from_fallback_index: 0,
                    to_fallback_index: 1,
                    error,
                    attempts_on_from: 1,
                },
            ),
            attempt_started(session, 8, run, fallback, Some("high")),
            text_delta(session, 9, run, fallback, "fallback answer"),
        ]);
        let mut store = StateStore::default();
        for event in events {
            assert!(store.apply_event(event));
        }
        let state = &store.sessions[&session];
        let expected: &[&str] = if committed_first {
            &[
                "assistant[text:first answer]",
                "assistant[text:fallback answer]",
            ]
        } else {
            &["assistant[text:fallback answer]"]
        };
        assert_eq!(transcript_shape(state), expected);
        let rendered = snapshot_lines(&transcript_layout(state, None, 200).lines);
        assert!(!rendered.contains("now using"), "{rendered}");
        let position = |needle: &str| {
            rendered
                .find(needle)
                .unwrap_or_else(|| panic!("missing {needle:?} in:\n{rendered}"))
        };
        let abandoned = position("model attempt abandoned");
        let fallback_row = position("model fallback");
        let fallback_header = position("primary • gateway/arbitrary-model • high");
        assert!(
            abandoned < fallback_row && fallback_row < fallback_header,
            "{rendered}"
        );
        if committed_first {
            assert!(position("first answer") < abandoned, "{rendered}");
        } else {
            assert!(!rendered.contains("arbitrary-model[base]"), "{rendered}");
        }
    }
}

#[test]
fn multi_attempt_run_merges_committed_turns_and_tool_in_order() {
    let session = SessionId::new_v7();
    let run = run_id();
    let first_attempt = AttemptId::new_v7();
    let second_attempt = AttemptId::new_v7();
    let call_id = ToolCallId::new_v7();
    let events = vec![
        attempt_started(session, 1, run, first_attempt, None),
        turn_committed(
            session,
            2,
            run,
            first_attempt,
            10,
            vec![text_part("turn one"), tool_part("call-one")],
            Vec::new(),
            None,
        ),
        tool_started_at(session, 3, run, call_id, 10, "call-one", 1, "bash", None),
        attempt_started(session, 4, run, second_attempt, None),
        turn_committed(
            session,
            5,
            run,
            second_attempt,
            11,
            vec![reasoning_part("turn two thought"), text_part("turn two")],
            Vec::new(),
            None,
        ),
    ];
    let mut store = StateStore::default();
    for event in events {
        assert!(store.apply_event(event));
    }
    let state = &store.sessions[&session];
    assert_eq!(assistant_projection(state).len(), 1);
    let children = match state
        .transcript
        .iter()
        .find(|item| matches!(item, TranscriptItem::Assistant { .. }))
        .expect("assistant")
    {
        TranscriptItem::Assistant { children, .. } => children,
        _ => unreachable!(),
    };
    assert!(matches!(
        children.as_slice(),
        [
            AssistantChild::Text { markdown: first, .. },
            AssistantChild::Tool { call_id: linked },
            AssistantChild::Thinking { text: thought, .. },
            AssistantChild::Text { markdown: second, .. },
        ] if first.as_str() == "turn one"
            && *linked == call_id
            && thought == "turn two thought"
            && second.as_str() == "turn two"
    ));
}

#[test]
fn retry_started_before_input_promotion_rebinds_without_losing_committed_tools() {
    for variant in [None, Some("high")] {
        let mut retry_model = resolved_model(variant);
        if variant.is_some() {
            retry_model.selection.model = "gateway/fallback-model".parse().unwrap();
            retry_model.model_id =
                cookie_agent_protocol::ProviderModelId::new("fallback-model").unwrap();
            retry_model.selection_fingerprint = Sha256Digest::of_bytes(b"fallback selection");
        }
        let suffix = if variant.is_some() {
            vec![resolved_model(None), retry_model.clone()]
        } else {
            vec![resolved_model(None)]
        };
        let session = SessionId::new_v7();
        let run = run_id();
        let first = AttemptId::new_v7();
        let failed = AttemptId::new_v7();
        let retry = AttemptId::new_v7();
        let next = AttemptId::new_v7();
        let call = ToolCallId::new_v7();
        let control = ProducerMessageId::new_v7();
        let plugin = ProducerMessageId::new_v7();
        let mut events = vec![
            session_created(session, 1),
            run_started_with_suffix(session, 2, run, suffix),
            attempt_started(session, 3, run, first, None),
            text_delta(session, 4, run, first, "before steering"),
            turn_committed(
                session,
                5,
                run,
                first,
                5,
                vec![text_part("before steering"), tool_part("call-one")],
                Vec::new(),
                None,
            ),
            tool_started_at(session, 6, run, call, 5, "call-one", 1, "bash", None),
            tool_terminated(
                session,
                7,
                run,
                call,
                5,
                "call-one",
                cookie_agent_protocol::ToolTerminationOutcome::Completed,
            ),
            attempt_started(session, 8, run, failed, None),
            text_delta(session, 9, run, failed, "abandoned partial"),
            event(
                session,
                10,
                run,
                EventPayload::AttemptAbandoned {
                    attempt_id: failed,
                    model_error: None,
                },
            ),
            producer_accepted(
                session,
                11,
                control,
                ProducerOwner::GoalControl {
                    goal_id: GoalId::new_v7(),
                },
                ProducerDeliveryMode::Steer,
                "cancel steering",
                None,
            ),
            producer_accepted(
                session,
                12,
                plugin,
                ProducerOwner::external(
                    cookie_agent_protocol::ProducerSource::plugin("test").unwrap(),
                    cookie_agent_protocol::ProducerName::default_name(),
                ),
                ProducerDeliveryMode::Steer,
                "plugin steering",
                None,
            ),
            event(
                session,
                13,
                run,
                EventPayload::UserInputAdmitted {
                    content: "user steering".into(),
                    client_input_id: None,
                },
            ),
            // stream_attempt emits retry/fallback metadata BEFORE prompt_events
            // promotes inputs received during backoff (model_loop.rs:1346).
            attempt_started(session, 14, run, retry, variant),
            event(
                session,
                15,
                run,
                EventPayload::ProducerMessageAdmitted {
                    message_id: control,
                },
            ),
            event(
                session,
                16,
                run,
                EventPayload::UserInputSubmitted {
                    content: "user steering".into(),
                    client_input_id: None,
                },
            ),
            event(
                session,
                17,
                run,
                EventPayload::UserInputApplied { user_input_seq: 16 },
            ),
            event(
                session,
                18,
                run,
                EventPayload::ProducerMessageAdmitted { message_id: plugin },
            ),
            event(
                session,
                19,
                run,
                EventPayload::ProducerMessagesClaimed {
                    message_ids: vec![control, plugin],
                },
            ),
            reasoning_delta(session, 20, run, retry, "retry reasoning"),
            text_delta(session, 21, run, retry, "after steering"),
            turn_committed(
                session,
                22,
                run,
                retry,
                22,
                vec![
                    reasoning_part("retry reasoning"),
                    text_part("after steering"),
                ],
                Vec::new(),
                variant,
            ),
            usage_recorded(session, 23, run, 5, Some(10)),
            usage_recorded(session, 24, run, 22, Some(20)),
            attempt_started(session, 25, run, next, variant),
            text_delta(session, 26, run, next, "latest response"),
            turn_committed(
                session,
                27,
                run,
                next,
                27,
                vec![text_part("latest response")],
                Vec::new(),
                variant,
            ),
        ];
        for stored in &mut events {
            stored.timestamp = Timestamp::new(stored.seq as i64, 0).unwrap();
            if let EventPayload::ModelAttemptStarted {
                attempt_id,
                attempt_ordinal,
                retry_ordinal,
                fallback_index,
                resolved_model,
                ..
            } = &mut stored.payload
            {
                *attempt_ordinal = match stored.seq {
                    3 => 1,
                    8 => 2,
                    14 => 3,
                    25 => 4,
                    _ => unreachable!(),
                };
                if *attempt_id == retry || *attempt_id == next {
                    *resolved_model = retry_model.clone();
                    *fallback_index = u32::from(variant.is_some());
                    *retry_ordinal = u32::from(*attempt_id == retry && variant.is_none());
                }
            }
            if let EventPayload::ModelTurnCommitted {
                input_through_seq,
                resolved_model,
                ..
            } = &mut stored.payload
            {
                *input_through_seq = match stored.seq {
                    5 => 2,
                    22 => 19,
                    27 => 22,
                    _ => unreachable!(),
                };
                if stored.seq != 5 {
                    *resolved_model = retry_model.clone();
                }
            }
            if stored.seq == 24
                && let EventPayload::ModelUsageRecorded { resolved_model, .. } = &mut stored.payload
            {
                *resolved_model = retry_model.clone();
            }
        }
        let events = with_output_markers(events);
        let mut live = StateStore::default();
        let mut cache = LayoutCache::default();
        let expanded = HashSet::from([BlockId::Tool(call)]);
        let mut split_id = None;
        for (index, stored) in events.iter().enumerate() {
            assert!(live.apply_event(stored.clone()));
            let state = &live.sessions[&session];
            let mut replay = StateStore::default();
            assert!(replay.rebuild_session(session, 0, durable(&events[..=index])));
            let settled = settled(&events[..=index]);
            ensure_cached_transcript_layout(
                &mut cache,
                session,
                state,
                None,
                Some(&expanded),
                80,
                &Theme::default(),
                &PlainHighlighter,
                crate::state::EventLevel::Warning,
                0,
                &crate::state::ModelDisplayNames::default(),
            );
            let layout = |state: &SessionState| {
                transcript_layout_with_level(
                    state,
                    Some(&expanded),
                    80,
                    &Theme::default(),
                    &PlainHighlighter,
                    crate::state::EventLevel::Warning,
                )
            };
            let fresh = layout(state);
            let rebuilt = layout(&replay.sessions[&session]);
            assert_eq!(cache.layout.lines.to_vec(), fresh.lines);
            assert_eq!(cache.layout.regions, fresh.regions);
            assert_eq!(cache.layout.user_regions, fresh.user_regions);
            if settled {
                assert_eq!(fresh.lines, rebuilt.lines);
                assert_eq!(fresh.regions, rebuilt.regions);
                assert_eq!(fresh.user_regions, rebuilt.user_regions);
            }
            if stored.seq >= 15 {
                let assistants = state
                    .transcript
                    .iter()
                    .filter(|item| matches!(item, TranscriptItem::Assistant { .. }))
                    .collect::<Vec<_>>();
                assert_eq!(
                    assistants.len(),
                    2,
                    "retry must own a post-input block before streaming"
                );
                let old = assistants[0];
                let new = assistants[1];
                assert_eq!(
                    *split_id.get_or_insert(new.id()),
                    new.id(),
                    "multiple boundaries reuse the empty retry block"
                );
                assert!(
                    matches!(old, TranscriptItem::Assistant { children, attribution, .. }
                        if attribution.variant_label() == "base" && matches!(children.as_slice(), [AssistantChild::Text { markdown, .. }, AssistantChild::Tool { call_id }]
                            if markdown.as_str() == "before steering" && *call_id == call))
                );
                assert!(
                    matches!(new, TranscriptItem::Assistant { attribution, .. } if attribution.resolved_model == retry_model)
                );
                assert_eq!(state.turn_items[&5], old.id());
            }
            if stored.seq == 19 {
                let ordered = state
                    .transcript
                    .iter()
                    .filter(|item| {
                        matches!(
                            item,
                            TranscriptItem::Assistant { .. }
                                | TranscriptItem::ProducerMessage { .. }
                                | TranscriptItem::User { .. }
                        )
                    })
                    .collect::<Vec<_>>();
                assert!(
                    matches!(ordered.as_slice(), [TranscriptItem::Assistant { .. }, TranscriptItem::ProducerMessage { message_id: a, .. }, TranscriptItem::User { .. }, TranscriptItem::ProducerMessage { message_id: b, .. }, TranscriptItem::Assistant { .. }] if *a == control && *b == plugin)
                );
            }
        }
        let state = &live.sessions[&session];
        let before = state.turn_items[&5];
        let after = state.turn_items[&22];
        assert_ne!(before, after);
        assert_eq!(after, state.turn_items[&27]);
        assert_eq!(state.assistant_metrics.len(), 2);
        assert_eq!(state.assistant_metrics[&before].timed_turns, 1);
        assert_eq!(state.assistant_metrics[&before].timed_output_tokens, 4);
        assert_eq!(
            state.assistant_metrics[&before].estimated_cost_pico_usd,
            Some(10)
        );
        assert_eq!(state.assistant_metrics[&after].timed_turns, 2);
        assert_eq!(state.assistant_metrics[&after].timed_output_tokens, 8);
        assert_eq!(
            state.assistant_metrics[&after].estimated_cost_pico_usd,
            Some(20)
        );
        assert_eq!(state.tools[&call].status, ToolStatus::Completed);
        assert!(state.pending_inputs.is_empty());
        let rendered = snapshot_lines(&cache.layout.lines.to_vec());
        let mut cursor = 0;
        for text in [
            "before steering",
            "◇ ▸ goal control · steer",
            "user steering",
            "◇ ▸ plugin:test · default · steer",
            "after steering",
            "latest response",
        ] {
            cursor += rendered[cursor..]
                .find(text)
                .unwrap_or_else(|| panic!("missing ordered {text}: {rendered}"))
                + text.len();
        }
        assert!(!rendered.contains("abandoned partial"));
    }
}

#[test]
fn input_boundary_does_not_relocate_an_already_streaming_attempt() {
    let session = SessionId::new_v7();
    let run = run_id();
    let first = AttemptId::new_v7();
    let streaming = AttemptId::new_v7();
    let next = AttemptId::new_v7();
    let message_id = ProducerMessageId::new_v7();
    let mut events = vec![
        attempt_started(session, 1, run, first, None),
        turn_committed(
            session,
            2,
            run,
            first,
            2,
            vec![text_part("committed prefix")],
            Vec::new(),
            None,
        ),
        attempt_started(session, 3, run, streaming, None),
        text_delta(session, 4, run, streaming, "already streaming"),
        producer_accepted(
            session,
            5,
            message_id,
            ProducerOwner::external(
                cookie_agent_protocol::ProducerSource::plugin("test").unwrap(),
                cookie_agent_protocol::ProducerName::default_name(),
            ),
            ProducerDeliveryMode::Steer,
            "late input",
            None,
        ),
        event(
            session,
            6,
            run,
            EventPayload::ProducerMessageAdmitted { message_id },
        ),
        text_delta(session, 7, run, streaming, " complete"),
        turn_committed(
            session,
            8,
            run,
            streaming,
            8,
            vec![text_part("already streaming complete")],
            Vec::new(),
            None,
        ),
        attempt_started(session, 9, run, next, None),
        turn_committed(
            session,
            10,
            run,
            next,
            10,
            vec![text_part("next response")],
            Vec::new(),
            None,
        ),
    ];
    if let EventPayload::ModelTurnCommitted {
        input_through_seq, ..
    } = &mut events[7].payload
    {
        *input_through_seq = 3;
    }
    let events = with_output_markers(events);
    let mut live = StateStore::default();
    for stored in &events {
        assert!(live.apply_event(stored.clone()));
    }
    let state = &live.sessions[&session];
    let projection = assistant_projection(state);
    assert_eq!(projection.len(), 2);
    assert!(
        projection[0]
            .2
            .iter()
            .any(|text| text.contains("committed prefix"))
    );
    assert!(
        projection[0]
            .2
            .iter()
            .any(|text| text.contains("already streaming complete"))
    );
    assert_eq!(state.turn_items[&2], state.turn_items[&8]);
    assert_ne!(state.turn_items[&8], state.turn_items[&10]);
    let mut replay = StateStore::default();
    assert!(replay.rebuild_session(session, 0, durable(&events)));
    assert_eq!(projection, assistant_projection(&replay.sessions[&session]));
}

#[test]
fn goal_activation_precedes_triggered_streaming_and_preserves_existing_output() {
    for existing_run in [false, true] {
        let session = SessionId::new_v7();
        let run = run_id();
        let goal_id = GoalId::new_v7();
        let reminder_id = ProducerMessageId::new_v7();
        let attempts = std::array::from_fn::<_, 4, _>(|_| AttemptId::new_v7());
        let commit = |attempt, turn_seq, input, text| {
            let mut stored = turn_committed(
                session,
                0,
                run,
                attempt,
                turn_seq,
                vec![text_part(text)],
                Vec::new(),
                None,
            );
            let EventPayload::ModelTurnCommitted {
                input_through_seq, ..
            } = &mut stored.payload
            else {
                unreachable!()
            };
            *input_through_seq = input;
            stored
        };
        let mut events = vec![session_created(session, 0)];
        if existing_run {
            events.extend([
                run_started_with_suffix(session, 0, run, vec![resolved_model(None)]),
                attempt_started(session, 0, run, attempts[0], None),
                text_delta(session, 0, run, attempts[0], "old committed"),
                commit(attempts[0], 1, 2, "old committed"),
                attempt_started(session, 0, run, attempts[1], None),
                text_delta(session, 0, run, attempts[1], "old partial"),
            ]);
        }
        let activation_index = events.len();
        events.push(runless_event(
            session,
            0,
            EventPayload::GoalActivated {
                goal_id,
                objective: "finish  the parser".into(),
                requirements: Vec::new(),
                introduced: false,
                revision: 1,
                selection: None,
            },
        ));
        if existing_run {
            // This response was already in flight before activation. Its
            // prior committed prefix and partial must not migrate or vanish.
            events.extend([
                text_delta(session, 0, run, attempts[1], " finished"),
                commit(attempts[1], 2, 5, "old partial finished"),
            ]);
        }
        events.push(runless_event(
            session,
            0,
            EventPayload::ProducerMessageAccepted {
                description: cookie_agent_protocol::SafeDisplayText::new(
                    "Goal started: finish the parser",
                )
                .unwrap(),
                message_id: reminder_id,
                producer_owner: ProducerOwner::Goal { goal_id },
                mode: ProducerDeliveryMode::Steer,
                idempotency_key: cookie_agent_protocol::ProducerIdempotencyKey::new(
                    "initial goal input",
                )
                .unwrap(),
                body: "INTERNAL GOAL INPUT".into(),
                reminder: Some(cookie_agent_protocol::GoalReminderIdentity {
                    goal_id,
                    revision: 1,
                    kind: cookie_agent_protocol::GoalReminderKind::Started,
                }),
                agent_hop: None,
                retained_output: None,
            },
        ));
        if !existing_run {
            events.push(run_started_with_suffix(
                session,
                0,
                run,
                vec![resolved_model(None)],
            ));
        }
        events.extend([
            event(
                session,
                0,
                run,
                EventPayload::ProducerMessageAdmitted {
                    message_id: reminder_id,
                },
            ),
            event(
                session,
                0,
                run,
                EventPayload::ProducerMessagesClaimed {
                    message_ids: vec![reminder_id],
                },
            ),
        ]);
        let input = events.len() as u64;
        events.extend([
            attempt_started(session, 0, run, attempts[2], None),
            text_delta(session, 0, run, attempts[2], "new response"),
            commit(attempts[2], 3, input, "new response"),
            event(
                session,
                0,
                run,
                EventPayload::ProducerMessageConsumed {
                    message_id: reminder_id,
                    run_id: run,
                },
            ),
            event(
                session,
                0,
                run,
                EventPayload::ProducerMessagesReleased { claim_seq: input },
            ),
            attempt_started(session, 0, run, attempts[3], None),
            text_delta(session, 0, run, attempts[3], "next response"),
            commit(attempts[3], 4, input + 5, "next response"),
        ]);
        for (index, stored) in events.iter_mut().enumerate() {
            stored.seq = index as u64 + 1;
            stored.timestamp = Timestamp::new(stored.seq as i64, 0).unwrap();
        }
        let activation_seq = events[activation_index].seq;
        let events = with_output_markers(events);
        let activation_index = events
            .iter()
            .position(|stored| stored.seq == activation_seq)
            .expect("activation event");
        let mut live = StateStore::default();
        let mut caches = [LayoutCache::default(), LayoutCache::default()];
        for (index, stored) in events.iter().enumerate() {
            assert!(live.apply_event(stored.clone()));
            let mut replay = StateStore::default();
            assert!(replay.rebuild_session(session, 0, durable(&events[..=index])));
            let settled = settled(&events[..=index]);
            let state = &live.sessions[&session];
            for (width, cache) in [18, 80].into_iter().zip(&mut caches) {
                ensure_cached_transcript_layout(
                    cache,
                    session,
                    state,
                    None,
                    None,
                    width,
                    &Theme::default(),
                    &PlainHighlighter,
                    crate::state::EventLevel::Warning,
                    0,
                    &crate::state::ModelDisplayNames::default(),
                );
                let rebuilt = transcript_layout_with_level(
                    &replay.sessions[&session],
                    None,
                    width,
                    &Theme::default(),
                    &PlainHighlighter,
                    crate::state::EventLevel::Warning,
                );
                if settled {
                    assert_eq!(
                        cache.layout.lines.to_vec(),
                        rebuilt.lines,
                        "seq {} existing {existing_run}",
                        stored.seq
                    );
                    assert_eq!(cache.layout.regions, rebuilt.regions);
                }
                assert!(
                    cache.layout.user_regions.is_empty(),
                    "goal action is not a model prompt"
                );
                assert!(
                    cache
                        .layout
                        .lines
                        .iter()
                        .all(|line| line.width() <= usize::from(width))
                );
            }
            if index >= activation_index {
                let rendered = snapshot_lines(&caches[1].layout.lines.to_vec());
                let action = rendered.find("/goal finish  the parser").unwrap();
                assert_eq!(rendered.matches("/goal finish  the parser").count(), 1);
                assert!(rendered.contains("-- Action"));
                if stored.seq >= input {
                    let started = rendered.find("Goal started:").unwrap();
                    assert_eq!(rendered.matches("Goal started:").count(), 1);
                    assert!(action < started);
                    for text in ["new response", "next response"] {
                        if let Some(response) = rendered.find(text) {
                            assert!(started < response);
                        }
                    }
                } else {
                    assert!(
                        !rendered.contains("Goal started:"),
                        "start remains in the pending queue before claim"
                    );
                }
                if existing_run {
                    assert!(rendered.find("old committed").unwrap() < action);
                    assert!(rendered.find("old partial").unwrap() < action);
                }
            }
        }
        let state = &live.sessions[&session];
        let assistants = assistant_projection(state);
        let rendered = snapshot_lines(&caches[1].layout.lines.to_vec());
        assert_eq!(rendered.matches("Goal started:").count(), 1);
        assert!(!rendered.contains("Continue"));
        assert_eq!(assistants.len(), if existing_run { 2 } else { 1 });
        assert!(
            assistants
                .last()
                .unwrap()
                .2
                .iter()
                .any(|part| part.contains("new response"))
        );
        assert!(
            assistants
                .last()
                .unwrap()
                .2
                .iter()
                .any(|part| part.contains("next response"))
        );
        assert!(state.pending_inputs.is_empty());
        assert!(state.voided_inputs.is_empty());
        assert_eq!(state.goal.as_ref().unwrap().status, GoalStatus::Active);
        let version = state.version;
        let item_count = state.transcript.len();
        assert!(live.apply_event(events[activation_index].clone()));
        assert_eq!(live.sessions[&session].version, version);
        assert_eq!(live.sessions[&session].transcript.len(), item_count);
    }
}

#[test]
fn steering_boundaries_split_assistants_in_model_input_order_live_and_replay() {
    let session = SessionId::new_v7();
    let run = run_id();
    let attempts = std::array::from_fn::<_, 5, _>(|_| AttemptId::new_v7());
    let call = ToolCallId::new_v7();
    let goal_id = GoalId::new_v7();
    let pause = ProducerMessageId::new_v7();
    let cancel = ProducerMessageId::new_v7();
    let control = |message_id, body: &str| EventPayload::ProducerMessageAccepted {
        description: Default::default(),
        message_id,
        producer_owner: ProducerOwner::GoalControl { goal_id },
        mode: ProducerDeliveryMode::Steer,
        idempotency_key: cookie_agent_protocol::ProducerIdempotencyKey::new(body).unwrap(),
        body: body.into(),
        reminder: None,
        agent_hop: None,
        retained_output: None,
    };
    let commit = |seq, attempt, input, content, variant| {
        let mut stored = turn_committed(
            session,
            seq,
            run,
            attempt,
            seq,
            content,
            Vec::new(),
            variant,
        );
        let EventPayload::ModelTurnCommitted {
            input_through_seq, ..
        } = &mut stored.payload
        else {
            unreachable!()
        };
        *input_through_seq = input;
        stored
    };
    let mut events = vec![
        session_created(session, 1),
        run_started_with_suffix(session, 2, run, vec![resolved_model(None)]),
        event(
            session,
            3,
            run,
            EventPayload::UserInputSubmitted {
                content: "initial request".into(),
                client_input_id: None,
            },
        ),
        event(
            session,
            4,
            run,
            EventPayload::UserInputApplied { user_input_seq: 3 },
        ),
        attempt_started(session, 5, run, attempts[0], None),
        text_delta(session, 6, run, attempts[0], "before steering"),
        commit(
            7,
            attempts[0],
            4,
            vec![text_part("before steering"), tool_part("call-one")],
            None,
        ),
        tool_started_at(session, 8, run, call, 7, "call-one", 1, "bash", None),
        runless_event(
            session,
            9,
            EventPayload::GoalActivated {
                goal_id,
                objective: "test objective".into(),
                requirements: Vec::new(),
                introduced: false,
                revision: 1,
                selection: None,
            },
        ),
        runless_event(
            session,
            10,
            EventPayload::GoalLifecycleChanged {
                goal_id,
                status: GoalStatus::Paused,
                requirements: None,
                reason: None,
                revision: 2,
                selection: None,
            },
        ),
        // Receipt during tool work is not the model-visible boundary.
        runless_event(session, 11, control(pause, "pause steering")),
        event(
            session,
            12,
            run,
            EventPayload::GoalChecklistRevised {
                goal_id,
                requirements: Vec::new(),
                revision: 3,
            },
        ),
        tool_terminated(
            session,
            13,
            run,
            call,
            7,
            "call-one",
            cookie_agent_protocol::ToolTerminationOutcome::Completed,
        ),
        event(
            session,
            14,
            run,
            EventPayload::ProducerMessageAdmitted { message_id: pause },
        ),
        event(
            session,
            15,
            run,
            EventPayload::ProducerMessagesClaimed {
                message_ids: vec![pause],
            },
        ),
        attempt_started(session, 16, run, attempts[1], None),
        text_delta(session, 17, run, attempts[1], "after pause"),
        runless_event(
            session,
            18,
            EventPayload::GoalLifecycleChanged {
                goal_id,
                status: GoalStatus::Cancelled,
                requirements: None,
                reason: None,
                revision: 4,
                selection: None,
            },
        ),
        runless_event(session, 19, control(cancel, "cancel steering")),
        text_delta(session, 20, run, attempts[1], " still before cancel"),
        commit(
            21,
            attempts[1],
            15,
            vec![text_part("after pause still before cancel")],
            None,
        ),
        // Consumption is recorded after the response, not where it belongs visually.
        event(
            session,
            22,
            run,
            EventPayload::ProducerMessageConsumed {
                message_id: pause,
                run_id: run,
            },
        ),
        event(
            session,
            23,
            run,
            EventPayload::ProducerMessagesReleased { claim_seq: 15 },
        ),
        event(
            session,
            24,
            run,
            EventPayload::ProducerMessageAdmitted { message_id: cancel },
        ),
        event(
            session,
            25,
            run,
            EventPayload::ProducerMessagesClaimed {
                message_ids: vec![cancel],
            },
        ),
        attempt_started(session, 26, run, attempts[2], None),
        event(
            session,
            27,
            run,
            EventPayload::UserInputAdmitted {
                content: "user steering".into(),
                client_input_id: None,
            },
        ),
        commit(28, attempts[2], 25, vec![text_part("after cancel")], None),
        event(
            session,
            29,
            run,
            EventPayload::ProducerMessageConsumed {
                message_id: cancel,
                run_id: run,
            },
        ),
        event(
            session,
            30,
            run,
            EventPayload::ProducerMessagesReleased { claim_seq: 25 },
        ),
        event(
            session,
            31,
            run,
            EventPayload::UserInputSubmitted {
                content: "user steering".into(),
                client_input_id: None,
            },
        ),
        event(
            session,
            32,
            run,
            EventPayload::UserInputApplied { user_input_seq: 31 },
        ),
        attempt_started(session, 33, run, attempts[3], Some("high")),
        text_delta(session, 34, run, attempts[3], "after user"),
        text_delta(session, 35, run, attempts[3], " appended"),
        commit(
            36,
            attempts[3],
            32,
            vec![text_part("after user appended")],
            Some("high"),
        ),
        attempt_started(session, 37, run, attempts[4], Some("high")),
        text_delta(session, 38, run, attempts[4], "latest turn"),
        commit(
            39,
            attempts[4],
            36,
            vec![text_part("latest turn")],
            Some("high"),
        ),
    ];
    for stored in &mut events {
        stored.timestamp = Timestamp::new(stored.seq as i64, 0).unwrap();
    }
    let events = with_output_markers(events);
    let mut live = StateStore::default();
    let mut caches = [LayoutCache::default(), LayoutCache::default()];
    let expanded = HashSet::from([BlockId::Tool(call)]);
    for (index, stored) in events.iter().enumerate() {
        assert!(live.apply_event(stored.clone()));
        let state = &live.sessions[&session];
        let mut replay = StateStore::default();
        assert!(replay.rebuild_session(session, 0, durable(&events[..=index])));
        let settled = settled(&events[..=index]);
        if settled {
            assert_eq!(
                assistant_projection(state),
                assistant_projection(&replay.sessions[&session])
            );
        }
        for (width, cache) in [18, 80].into_iter().zip(&mut caches) {
            ensure_cached_transcript_layout(
                cache,
                session,
                state,
                None,
                Some(&expanded),
                width,
                &Theme::default(),
                &PlainHighlighter,
                crate::state::EventLevel::Warning,
                0,
                &crate::state::ModelDisplayNames::default(),
            );
            let layout = |state: &SessionState| {
                transcript_layout_with_level(
                    state,
                    Some(&expanded),
                    width,
                    &Theme::default(),
                    &PlainHighlighter,
                    crate::state::EventLevel::Warning,
                )
            };
            let fresh = layout(state);
            let rebuilt = layout(&replay.sessions[&session]);
            assert_eq!(
                cache.layout.lines.to_vec(),
                fresh.lines,
                "cached seq {} width {width}",
                stored.seq
            );
            assert_eq!(cache.layout.regions, fresh.regions);
            assert_eq!(cache.layout.user_regions, fresh.user_regions);
            if settled {
                assert_eq!(
                    fresh.lines, rebuilt.lines,
                    "replay seq {} width {width}",
                    stored.seq
                );
                assert_eq!(fresh.regions, rebuilt.regions);
                assert_eq!(fresh.user_regions, rebuilt.user_regions);
            }
            for line in &fresh.lines {
                assert!(
                    line.width() <= usize::from(width),
                    "seq {} width {width}: {line}",
                    stored.seq
                );
            }
        }
        if stored.seq == 13 {
            assert_eq!(assistant_projection(state).len(), 1);
            assert!(state.open_run_assistant.is_some());
            assert!(state.pending_inputs.is_empty());
        }
        if stored.seq == 20 {
            let projection = assistant_projection(state);
            assert_eq!(projection.len(), 2, "acceptance must not split streaming");
            assert!(
                projection[1]
                    .2
                    .iter()
                    .any(|text| text.contains("after pause still before cancel"))
            );
            let rendered = snapshot_lines(&caches[1].layout.lines.to_vec());
            assert!(
                !rendered.contains("pause steering"),
                "claimed is not consumed"
            );
        }
    }
    let state = &live.sessions[&session];
    let conversation = state
        .transcript
        .iter()
        .filter_map(|item| match item {
            TranscriptItem::User { markdown, .. } => Some(format!("user: {}", markdown.as_str())),
            TranscriptItem::Assistant {
                children,
                attribution,
                id,
                ..
            } => {
                assert_eq!(attribution.agent, agent_id());
                let texts = children
                    .iter()
                    .filter_map(|child| match child {
                        AssistantChild::Text { markdown, .. } => Some(markdown.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                let metrics = state.assistant_metrics[id];
                assert_eq!(metrics.timed_turns, if texts.len() == 2 { 2 } else { 1 });
                assert_eq!(metrics.context_tokens, Some(14));
                Some(format!("assistant: {}", texts.join(" | ")))
            }
            TranscriptItem::ProducerMessage { body, status, .. } => {
                assert_eq!(*status, crate::state::ProducerMessageStatus::Consumed);
                Some(format!("producer: {body}"))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        conversation,
        [
            "user: initial request",
            "assistant: before steering",
            "producer: pause steering",
            "assistant: after pause still before cancel",
            "producer: cancel steering",
            "assistant: after cancel",
            "user: user steering",
            "assistant: after user appended | latest turn",
        ]
    );
    let first_assistant = state
        .transcript
        .iter()
        .find(|item| matches!(item, TranscriptItem::Assistant { .. }))
        .unwrap();
    assert!(children_has_tool(first_assistant, call));
    assert_eq!(state.tools[&call].status, ToolStatus::Completed);
    assert_eq!(state.turn_items[&7], first_assistant.id());
    assert_ne!(state.turn_items[&7], state.turn_items[&21]);
    assert_eq!(state.turn_items[&36], state.turn_items[&39]);
    assert!(state.pending_inputs.is_empty());
    assert!(state.voided_inputs.is_empty());
    let layout = &caches[1].layout;
    assert_eq!(
        layout
            .user_regions
            .iter()
            .map(|region| region.seq)
            .collect::<Vec<_>>(),
        [3, 31]
    );
    let rendered = snapshot_lines(&layout.lines.to_vec());
    assert_eq!(rendered.matches("◇ ▸ goal control · steer").count(), 2);
    assert!(!rendered.contains("Continue"));
    assert_eq!(
        rendered
            .lines()
            .filter(|line| line
                .trim_end()
                .ends_with("primary • gateway/arbitrary-model"))
            .count(),
        3
    );
    assert_eq!(
        rendered
            .matches("primary • gateway/arbitrary-model • high")
            .count(),
        1
    );
}

#[test]
fn replayed_failure_diagnostic_precedes_output_beyond_the_render_budget() {
    let session = SessionId::new_v7();
    let run = run_id();
    let call_id = ToolCallId::new_v7();
    let output = "output line\n".repeat(1500);
    for streamed in [false, true] {
        let attempt = AttemptId::new_v7();
        let mut terminal = tool_terminated(
            session,
            5,
            run,
            call_id,
            3,
            "bash",
            cookie_agent_protocol::ToolTerminationOutcome::Failed,
        );
        let EventPayload::ToolCallTerminated { termination } = &mut terminal.payload else {
            unreachable!()
        };
        termination.error.as_mut().unwrap().message =
            SafeErrorMessage::new("bash timed out").unwrap();
        if !streamed {
            termination.result = Some(cookie_agent_protocol::PersistedToolResult {
                title: SafeDisplayText::new("Bash").unwrap(),
                output: output.clone(),
                display: Vec::new(),
                metadata: serde_json::Value::Null,
                background: None,
                retained_output: None,
                attachments: Vec::new(),
                additional_messages: Vec::new(),
                loaded_tools: Vec::new(),
            });
        }
        let mut events = vec![
            session_created(session, 1),
            attempt_started(session, 2, run, attempt, None),
            turn_committed(
                session,
                3,
                run,
                attempt,
                3,
                vec![tool_part("bash")],
                Vec::new(),
                None,
            ),
            tool_started(session, 4, run, call_id, 3, "bash"),
        ];
        if streamed {
            for (index, chunk) in output.as_bytes().chunks(440).enumerate() {
                events.push(event(
                    session,
                    5 + index as u64,
                    run,
                    EventPayload::ToolCallProgress {
                        tool_call_id: call_id,
                        message: SafeDisplayText::new("bash stdout").unwrap(),
                        display: Some(
                            cookie_agent_protocol::DisplayDelta::append(
                                0,
                                String::from_utf8(chunk.to_vec()).unwrap(),
                            )
                            .into(),
                        ),
                    },
                ));
            }
        }
        terminal.seq = events.last().unwrap().seq + 1;
        events.push(terminal);
        let mut store = StateStore::default();
        assert!(store.rebuild_session(session, 0, events));
        let state = &store.sessions[&session];
        assert!(!state.transcript.iter().any(|item| matches!(
            item,
            TranscriptItem::Event {
                level: crate::state::EventLevel::Error,
                ..
            }
        )));
        for expand_output in [false, true] {
            let mut expanded = HashSet::from([BlockId::Tool(call_id)]);
            if expand_output {
                expanded.insert(tool_output_id(call_id, ToolOutputSection::Detail));
            }
            let layout = transcript_layout(state, Some(&expanded), 80);
            let rows = layout
                .lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>();
            assert!(
                rows.iter().any(|row| row.contains("bash timed out")),
                "streamed={streamed}, expanded={expand_output}"
            );
            assert!(
                rows.iter()
                    .filter(|row| row.contains("output line"))
                    .count()
                    < 1500
            );
        }
    }
}

#[test]
fn rebuild_session_matches_live_run_assistant_projection() {
    let session = SessionId::new_v7();
    let run = run_id();
    let first = AttemptId::new_v7();
    let second = AttemptId::new_v7();
    let events = vec![
        attempt_started(session, 1, run, first, None),
        turn_committed(
            session,
            2,
            run,
            first,
            1,
            vec![text_part("first")],
            Vec::new(),
            None,
        ),
        attempt_started(session, 3, run, second, Some("high")),
        text_delta(session, 4, run, second, "partial"),
    ];
    let events = with_output_markers(events);
    let mut live = StateStore::default();
    for event in events.clone() {
        assert!(live.apply_event(event));
    }
    // A view that attaches mid-reply rebuilds from durable history, which
    // holds finished turns only: the in-flight attempt's streamed text is
    // live-only.
    let mut rebuilt = StateStore::default();
    assert!(rebuilt.rebuild_session(session, 0, durable(&events)));
    let finished = assistant_projection(&rebuilt.sessions[&session]);
    assert_eq!(finished.len(), 1);
    assert!(!finished[0].2.iter().any(|part| part.contains("partial")));
    // Live output arriving after the attach extends the in-flight attempt.
    rebuilt.apply_transient_for_generation(
        TransientEvent {
            session_id: session,
            run_id: Some(run),
            after_seq: 4,
            timestamp: Timestamp::now(),
            payload: EventPayload::TextDelta {
                attempt_id: second,
                text: "partial".into(),
            },
        },
        0,
    );
    assert_eq!(
        assistant_projection(&live.sessions[&session]),
        assistant_projection(&rebuilt.sessions[&session])
    );
    let live_projection = live.sessions[&session]
        .open_run_assistant
        .as_ref()
        .expect("live run projection");
    let rebuilt_projection = rebuilt.sessions[&session]
        .open_run_assistant
        .as_ref()
        .expect("rebuilt run projection");
    assert_eq!(live_projection.run_id, rebuilt_projection.run_id);
    assert_eq!(
        live_projection.committed_prefix,
        rebuilt_projection.committed_prefix
    );
    assert_eq!(
        live_projection.current_model,
        rebuilt_projection.current_model
    );
}

#[test]
fn a_second_run_starts_a_second_assistant_item() {
    let session = SessionId::new_v7();
    let first_run = run_id();
    let second_run = run_id();
    let first_attempt = AttemptId::new_v7();
    let second_attempt = AttemptId::new_v7();
    let mut store = StateStore::default();
    for event in [
        run_started_with_suffix(session, 1, first_run, vec![resolved_model(None)]),
        attempt_started(session, 2, first_run, first_attempt, None),
        text_delta(session, 3, first_run, first_attempt, "first run"),
        event(
            session,
            4,
            first_run,
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::completed(None)),
        ),
        run_started_with_suffix(session, 5, second_run, vec![resolved_model(None)]),
        attempt_started(session, 6, second_run, second_attempt, None),
        text_delta(session, 7, second_run, second_attempt, "second run"),
    ] {
        assert!(store.apply_event(event));
    }
    assert_eq!(assistant_projection(&store.sessions[&session]).len(), 2);
}

#[test]
fn committed_tools_with_same_content_index_link_to_their_own_turns() {
    let session = SessionId::new_v7();
    let run = run_id();
    let first_attempt = AttemptId::new_v7();
    let second_attempt = AttemptId::new_v7();
    let first_call = ToolCallId::new_v7();
    let second_call = ToolCallId::new_v7();
    let mut store = StateStore::default();
    for event in [
        attempt_started(session, 1, run, first_attempt, None),
        turn_committed(
            session,
            2,
            run,
            first_attempt,
            10,
            vec![tool_part("first-call")],
            Vec::new(),
            None,
        ),
        attempt_started(session, 3, run, second_attempt, None),
        turn_committed(
            session,
            4,
            run,
            second_attempt,
            11,
            vec![tool_part("second-call")],
            Vec::new(),
            None,
        ),
        tool_started(session, 5, run, second_call, 11, "second-call"),
        tool_started(session, 6, run, first_call, 10, "first-call"),
    ] {
        assert!(store.apply_event(event));
    }
    let projection = assistant_projection(&store.sessions[&session]);
    assert_eq!(projection.len(), 1);
    assert_eq!(
        projection[0].2,
        vec![format!("tool:{first_call}"), format!("tool:{second_call}")]
    );
}

#[test]
fn runless_attempts_remain_one_item_per_attempt() {
    let session = SessionId::new_v7();
    let first = AttemptId::new_v7();
    let second = AttemptId::new_v7();
    let mut store = StateStore::default();
    for event in [
        runless_event(
            session,
            1,
            EventPayload::ModelAttemptStarted {
                attempt_id: first,
                attempt_ordinal: 1,
                fallback_index: 0,
                retry_ordinal: 0,
                resolved_model: resolved_model(None),
                prompt_fingerprint: Sha256Digest::of_bytes(b"first"),
            },
        ),
        runless_event(
            session,
            2,
            EventPayload::TextDelta {
                attempt_id: first,
                text: "first".into(),
            },
        ),
        runless_event(
            session,
            3,
            EventPayload::ModelAttemptStarted {
                attempt_id: second,
                attempt_ordinal: 2,
                fallback_index: 0,
                retry_ordinal: 0,
                resolved_model: resolved_model(None),
                prompt_fingerprint: Sha256Digest::of_bytes(b"second"),
            },
        ),
        runless_event(
            session,
            4,
            EventPayload::TextDelta {
                attempt_id: second,
                text: "second".into(),
            },
        ),
    ] {
        assert!(store.apply_event(event));
    }
    assert_eq!(assistant_projection(&store.sessions[&session]).len(), 2);
}

#[test]
fn tool_call_only_attempt_adds_no_empty_segments() {
    let session = SessionId::new_v7();
    let run = run_id();
    let attempt = AttemptId::new_v7();
    let mut store = StateStore::default();
    for event in [
        attempt_started(session, 1, run, attempt, None),
        turn_committed(
            session,
            2,
            run,
            attempt,
            9,
            vec![tool_part("only-call")],
            Vec::new(),
            None,
        ),
    ] {
        assert!(store.apply_event(event));
    }
    let projection = assistant_projection(&store.sessions[&session]);
    assert_eq!(projection[0].2, vec!["placeholder:9:0"]);
}

fn live_delta(
    session: SessionId,
    run: RunId,
    after_seq: u64,
    attempt: AttemptId,
    text: &str,
) -> crate::ClientDelivery {
    crate::ClientDelivery::Live {
        message: Box::new(cookie_agent_protocol::EventSubscriptionMessage::Transient {
            event: std::sync::Arc::new(TransientEvent {
                session_id: session,
                run_id: Some(run),
                after_seq,
                timestamp: Timestamp::now(),
                payload: EventPayload::TextDelta {
                    attempt_id: attempt,
                    text: text.into(),
                },
            }),
        }),
        generation: 0,
    }
}

fn replay(store: &mut StateStore, session: SessionId, events: &[StoredEvent]) {
    let final_seq = events.last().expect("replayed events").seq;
    let deliveries = std::iter::once(crate::ClientDelivery::ReplayStart {
        session_id: session,
        generation: 0,
        final_seq,
        rebuild: true,
        history: None,
    })
    .chain(
        events
            .iter()
            .map(|stored| crate::ClientDelivery::ReplayEvent {
                session_id: session,
                generation: 0,
                final_seq,
                event: Box::new(stored.clone()),
            }),
    )
    .chain(std::iter::once(crate::ClientDelivery::ReplayEnd {
        session_id: session,
        generation: 0,
        final_seq,
    }));
    for delivery in deliveries {
        assert!(matches!(
            store.apply_delivery(delivery),
            crate::state::DeliveryOutcome::Applied
        ));
    }
}

fn rendered(state: &SessionState) -> String {
    snapshot_lines(&transcript_layout(state, None, 80).lines)
}

fn has_error_row(state: &SessionState) -> bool {
    state.transcript.iter().any(|item| {
        matches!(
            item,
            crate::state::TranscriptItem::Event {
                level: crate::state::EventLevel::Error,
                ..
            }
        )
    })
}

/// A view attaching while a reply streams replays durable history, which
/// holds finished turns only, then extends the in-flight reply from the live
/// output that follows. Output it cannot place is ignored, not rendered.
#[test]
fn reattach_mid_reply_shows_finished_turns_then_subsequent_live_output() {
    let session = SessionId::new_v7();
    let run = run_id();
    let finished = AttemptId::new_v7();
    let streaming = AttemptId::new_v7();
    let history = vec![
        session_created(session, 1),
        run_started_with_suffix(session, 2, run, vec![resolved_model(None)]),
        attempt_started(session, 3, run, finished, None),
        turn_committed(
            session,
            4,
            run,
            finished,
            1,
            vec![text_part("finished turn")],
            Vec::new(),
            None,
        ),
        attempt_started(session, 5, run, streaming, None),
        event(
            session,
            6,
            run,
            EventPayload::ModelOutputStarted {
                attempt_id: streaming,
                kind: cookie_agent_protocol::StreamedOutputKind::Text,
            },
        ),
    ];
    let mut store = StateStore::default();
    replay(&mut store, session, &history);
    let attached = rendered(&store.sessions[&session]);
    assert!(attached.contains("finished turn"));
    assert!(!has_error_row(&store.sessions[&session]));

    // Output of an attempt this view never saw start, and output that does
    // not follow the replayed tip, are dropped.
    for delivery in [
        live_delta(session, run, 6, AttemptId::new_v7(), "unknown attempt"),
        live_delta(session, run, 5, streaming, "stale"),
        live_delta(session, run, 7, streaming, "ahead"),
    ] {
        assert!(matches!(
            store.apply_delivery(delivery),
            crate::state::DeliveryOutcome::Applied
        ));
    }
    assert_eq!(rendered(&store.sessions[&session]), attached);

    // The rest of the reply streams in after attach.
    for text in ["...rest of", " the reply"] {
        store.apply_delivery(live_delta(session, run, 6, streaming, text));
    }
    let streamed = rendered(&store.sessions[&session]);
    assert!(streamed.contains("finished turn"));
    assert!(streamed.contains("...rest of the reply"));
    assert_eq!(store.sessions[&session].last_seq, 6);

    // The commit replaces the partial view with the whole reply.
    let commit = turn_committed(
        session,
        7,
        run,
        streaming,
        2,
        vec![text_part("start of ...rest of the reply")],
        Vec::new(),
        None,
    );
    assert!(store.apply_event(commit.clone()));
    let committed = rendered(&store.sessions[&session]);
    assert!(committed.contains("start of ...rest of the reply"));
    assert!(!has_error_row(&store.sessions[&session]));

    // A reload renders the same finished history.
    let mut reloaded = StateStore::default();
    let mut all = history;
    all.push(commit);
    replay(&mut reloaded, session, &all);
    assert_eq!(
        assistant_projection(&reloaded.sessions[&session]),
        assistant_projection(&store.sessions[&session])
    );
}

/// A daemon that crashed mid-reply left no streamed output on disk; the
/// recovered run's interruption closes the in-flight attempt's block without
/// partial text.
#[test]
fn crash_mid_reply_replays_as_an_interrupted_run_without_partial_output() {
    let session = SessionId::new_v7();
    let run = run_id();
    let finished = AttemptId::new_v7();
    let crashed = AttemptId::new_v7();
    let history = vec![
        session_created(session, 1),
        run_started_with_suffix(session, 2, run, vec![resolved_model(None)]),
        attempt_started(session, 3, run, finished, None),
        turn_committed(
            session,
            4,
            run,
            finished,
            1,
            vec![text_part("finished turn")],
            Vec::new(),
            None,
        ),
        attempt_started(session, 5, run, crashed, None),
        event(
            session,
            6,
            run,
            EventPayload::ModelOutputStarted {
                attempt_id: crashed,
                kind: cookie_agent_protocol::StreamedOutputKind::Reasoning,
            },
        ),
        event(
            session,
            7,
            run,
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::Interrupted {
                reason: Some(SafeErrorMessage::new("daemon restart").unwrap()),
            }),
        ),
    ];
    let mut store = StateStore::default();
    replay(&mut store, session, &history);
    let state = &store.sessions[&session];
    let text = rendered(state);
    assert!(text.contains("finished turn"));
    assert!(text.contains("run interrupted: daemon restart"));
    assert!(state.attempts.is_empty());
    assert!(state.open_assistant.is_none());
    // Live output from the dead attempt cannot resurrect it.
    store.apply_delivery(live_delta(session, run, 7, crashed, "ghost"));
    assert!(!rendered(&store.sessions[&session]).contains("ghost"));
}

fn internal_agent_started(
    session: SessionId,
    seq: u64,
    run: RunId,
    invocation_id: cookie_agent_protocol::InternalAgentInvocationId,
    kind: cookie_agent_protocol::InternalAgentKind,
) -> StoredEvent {
    event(
        session,
        seq,
        run,
        EventPayload::InternalAgentStarted {
            invocation_id,
            internal_run_id: cookie_agent_protocol::InternalAgentRunId::new_v7(),
            kind,
            backend: cookie_agent_protocol::InternalAgentBackend::Model {
                resolved_model: resolved_model(None),
            },
            call: cookie_agent_protocol::SafeInternalAgentCall {
                name: cookie_agent_protocol::SafeCode::new("context_compaction").unwrap(),
                input_summary: SafeDisplayText::new("bounded input").unwrap(),
                input_digest: Sha256Digest::of_bytes(b"input"),
            },
        },
    )
}

fn compacting_delta(
    session: SessionId,
    seq: u64,
    run: RunId,
    invocation_id: cookie_agent_protocol::InternalAgentInvocationId,
    text: &str,
) -> StoredEvent {
    event(
        session,
        seq,
        run,
        EventPayload::InternalAgentTextDelta {
            invocation_id,
            text: text.into(),
        },
    )
}

#[test]
fn compaction_in_progress_streams_its_summary_until_the_agent_finishes() {
    let session = SessionId::new_v7();
    let run = run_id();
    let invocation = cookie_agent_protocol::InternalAgentInvocationId::new_v7();
    let mut store = StateStore::default();
    // Other internal agents never show a compaction row.
    assert!(store.apply_event(internal_agent_started(
        session,
        1,
        run,
        cookie_agent_protocol::InternalAgentInvocationId::new_v7(),
        cookie_agent_protocol::InternalAgentKind::SessionTitle,
    )));
    assert!(!store.sessions[&session].is_compacting());
    assert!(store.apply_event(internal_agent_started(
        session,
        2,
        run,
        invocation,
        cookie_agent_protocol::InternalAgentKind::ContextCompaction,
    )));
    assert!(store.sessions[&session].is_compacting());
    let open_blocks = HashSet::from([BlockId::Compacting(2)]);
    let render = |store: &StateStore, expanded: bool| {
        snapshot_lines(
            &transcript_layout(
                &store.sessions[&session],
                expanded.then_some(&open_blocks),
                80,
            )
            .lines,
        )
    };
    let label = cookie_agent_client_state::rows::COMPACTING_LABEL.to_lowercase();
    let collapsed = render(&store, false);
    assert!(collapsed.contains(&label), "{collapsed}");
    assert!(
        render(&store, true).contains("waiting for the summary"),
        "{}",
        render(&store, true)
    );

    for (seq, text) in [(2, "## Goal\nship it"), (2, " today\nnext: tests")] {
        assert!(store.apply_event(compacting_delta(session, seq, run, invocation, text)));
    }
    let open = render(&store, true);
    assert!(open.contains(&label), "{open}");
    // The summary so far, as formatted text.
    for line in ["Goal", "ship it today", "next: tests"] {
        assert!(open.contains(line), "{open}");
    }
    assert!(!render(&store, false).contains("ship it"));

    // A fallback model restarts the summary from scratch.
    assert!(store.apply_event(event(
        session,
        3,
        run,
        EventPayload::InternalAgentFallback {
            invocation_id: invocation,
            internal_run_id: cookie_agent_protocol::InternalAgentRunId::new_v7(),
            kind: cookie_agent_protocol::InternalAgentKind::ContextCompaction,
            from: cookie_agent_protocol::InternalAgentBackend::Model {
                resolved_model: resolved_model(None),
            },
            to: cookie_agent_protocol::InternalAgentBackend::Model {
                resolved_model: resolved_model(Some("high")),
            },
            failure: cookie_agent_protocol::InternalAgentFailure {
                code: cookie_agent_protocol::SafeCode::new("model_failure").unwrap(),
                message: SafeErrorMessage::new("failed").unwrap(),
                retryable: true,
                model_error: None,
            },
            attempts: 1,
        },
    )));
    assert!(render(&store, true).contains("waiting for the summary"));

    assert!(store.apply_event(event(
        session,
        4,
        run,
        EventPayload::internal_agent_finished(
            invocation,
            cookie_agent_protocol::InternalAgentRunId::new_v7(),
            cookie_agent_protocol::InternalAgentKind::ContextCompaction,
            cookie_agent_protocol::InternalAgentOutcome::Completed {
                result: cookie_agent_protocol::SafeInternalAgentResult {
                    output_summary: SafeDisplayText::new("validated output").unwrap(),
                    output_digest: Sha256Digest::of_bytes(b"summary"),
                }
            },
        ),
    )));
    assert!(!store.sessions[&session].is_compacting());
    assert!(!render(&store, false).contains(&label));
}

#[tokio::test]
async fn bottom_bar_reads_compacting_while_a_summary_is_produced() {
    let (mut app, session, run) = app_with_active_run().await;
    assert!(
        frame_rows(&mut app, 100, 12)
            .iter()
            .any(|row| row.contains("working"))
    );
    assert!(app.store.apply_event(internal_agent_started(
        session,
        1,
        run,
        cookie_agent_protocol::InternalAgentInvocationId::new_v7(),
        cookie_agent_protocol::InternalAgentKind::ContextCompaction,
    )));
    // A manual compaction has no active run but still animates.
    app.store.sessions.get_mut(&session).unwrap().active_run = None;
    assert!(app.animation_active());
    let rows = frame_rows(&mut app, 100, 12);
    assert!(
        rows.iter().any(|row| row.contains("compacting")),
        "{rows:#?}"
    );
    assert!(!rows.iter().any(|row| row.contains("working")), "{rows:#?}");
}

#[test]
fn native_compaction_shows_a_compacting_row_until_the_call_returns() {
    let session = SessionId::new_v7();
    let run = run_id();
    let mut store = StateStore::default();
    assert!(store.apply_event(internal_agent_started(
        session,
        1,
        run,
        cookie_agent_protocol::InternalAgentInvocationId::new_v7(),
        cookie_agent_protocol::InternalAgentKind::SessionTitle,
    )));
    let native = |payload: fn(cookie_agent_protocol::ResolvedModelRef) -> EventPayload| {
        event(session, 1, run, payload(resolved_model(None)))
    };
    let started = native(|resolved_model| EventPayload::NativeCompactionStarted { resolved_model });
    let finished =
        native(|resolved_model| EventPayload::NativeCompactionFinished { resolved_model });
    let compacting_rows = |store: &StateStore| {
        store.sessions[&session]
            .transcript
            .iter()
            .filter(|item| matches!(item, TranscriptItem::Compacting { .. }))
            .count()
    };

    assert!(store.apply_event(started.clone()));
    assert!(store.sessions[&session].is_compacting());
    let open_blocks = HashSet::from([BlockId::Compacting(1)]);
    let render = |store: &StateStore, expanded: bool| {
        snapshot_lines(
            &transcript_layout(
                &store.sessions[&session],
                expanded.then_some(&open_blocks),
                100,
            )
            .lines,
        )
    };
    let label = cookie_agent_client_state::rows::COMPACTING_LABEL.to_lowercase();
    // The native call is one of the compaction's jobs, named by its
    // provider, beside the summary it waits for.
    let collapsed = render(&store, false);
    assert!(collapsed.contains(&label), "{collapsed}");
    assert!(collapsed.contains("gateway native window"), "{collapsed}");

    assert!(store.apply_event(finished));
    assert!(!store.sessions[&session].is_compacting());

    // A failed native call hands the row over to the summarizer.
    assert!(store.apply_event(started));
    assert!(store.apply_event(internal_agent_started(
        session,
        2,
        run,
        cookie_agent_protocol::InternalAgentInvocationId::new_v7(),
        cookie_agent_protocol::InternalAgentKind::ContextCompaction,
    )));
    assert_eq!(compacting_rows(&store), 1);
    assert!(
        render(&store, false).contains(&label),
        "{}",
        render(&store, false)
    );
    assert!(
        store.sessions[&session]
            .transcript
            .iter()
            .any(|item| matches!(
                item,
                TranscriptItem::Compacting {
                    source: crate::state::CompactingSource::Summary { .. },
                    ..
                }
            ))
    );
}
