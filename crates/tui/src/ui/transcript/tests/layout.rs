use crate::ui::transcript::*;

use cookie_agent_protocol::{
    AttemptId, EventPayload, ModelSelection, SafeCode, SessionId, SessionTree, ToolCallId,
};

use jiff::Timestamp;

use ratatui::text::Line;

use crate::markdown::{MarkdownDocument, PlainHighlighter};

use crate::state::{AssistantChild, EventLevel, StateStore};

use crate::ui::app::DescendantEvent;

use crate::ui::events::RenderScheduler;

use super::support::*;

#[tokio::test]
async fn full_app_degrades_safely_on_tiny_terminals() {
    let mut app = test_app().await;
    let session = SessionId::new_v7();
    app.selected = Some(session);
    app.tree_root = Some(session);
    app.store.sessions.insert(
        session,
        assistant_state(vec![
            AssistantChild::Thinking {
                id: 1,
                version: 0,
                text: "thought".into(),
            },
            AssistantChild::Text {
                id: 2,
                version: 0,
                markdown: MarkdownDocument::new("answer".into()),
            },
        ]),
    );
    for (width, height) in [(8, 4), (12, 6), (20, 8), (40, 12)] {
        rendered_frame(&mut app, width, height);
    }
}

#[test]
fn mono_and_tiny_transcripts_keep_one_header_and_no_standalone_blocks() {
    let state = assistant_state(vec![
        AssistantChild::Thinking {
            id: 1,
            version: 0,
            text: "thought".into(),
        },
        AssistantChild::Text {
            id: 2,
            version: 0,
            markdown: MarkdownDocument::new("answer".into()),
        },
    ]);
    for width in [4, 6, 12, 80] {
        let rendered = transcript_layout_with(
            &state,
            None,
            width,
            &Theme::new(
                crate::theme::ThemeKind::Default,
                crate::theme::ColorLevel::None,
            ),
            &PlainHighlighter,
        )
        .lines
        .iter()
        .map(|line| line.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        assert!(!rendered.contains("REASONING"));
        assert!(!rendered.contains("TOOL"));
        assert!(!rendered.contains("ASSISTANT"));
    }
}

#[test]
fn render_scheduler_coalesces_streams_and_prioritizes_input() {
    let mut scheduler = RenderScheduler::default();
    let now = std::time::Instant::now();
    assert!(scheduler.should_draw(now));
    scheduler.drew(now);
    assert!(!scheduler.pending());
    scheduler.mark_stream();
    assert!(scheduler.pending());
    assert!(!scheduler.should_draw(now));
    assert!(scheduler.should_draw(now + RenderScheduler::FRAME_INTERVAL));
    scheduler.mark_immediate();
    assert!(scheduler.should_draw(now));
}

#[test]
fn replay_evaluations_render_variant_scoped_discards() {
    let session = SessionId::new_v7();
    let run = run_id();
    let mut store = StateStore::default();
    let event = event(
        session,
        1,
        run,
        EventPayload::ModelReplayEvaluated {
            base_attempt_id: None,
            attempt_id: AttemptId::new_v7(),
            resolved_model: resolved_model(Some("high")),
            ordered_decisions: vec![
                cookie_agent_protocol::ReplayDecision {
                    history_index: 0,
                    disposition: cookie_agent_protocol::ReplayDisposition::Replayed,
                },
                cookie_agent_protocol::ReplayDecision {
                    history_index: 1,
                    disposition:
                        cookie_agent_protocol::ReplayDisposition::DiscardedForeignVariant {
                            found: None,
                            expected: Some(
                                cookie_agent_protocol::VariantId::new("high").expect("variant"),
                            ),
                        },
                },
            ],
        },
    );
    assert!(store.apply_event(event));
    let rendered = store.sessions[&session]
        .transcript
        .iter()
        .filter_map(|item| match item {
            TranscriptItem::Event { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("discarded foreign variant base (expected high)"));
    assert!(rendered.contains("gateway/arbitrary-model (high, openai-compatible)"));
}

#[test]
fn replay_projection_deduplicates_logical_transitions_without_losing_evidence() {
    let session = SessionId::new_v7();
    let first_run = run_id();
    let second_run = run_id();
    let resolved = resolved_model(None);
    let adapter_discard = cookie_agent_protocol::ReplayDisposition::DiscardedForeignAdapter {
        found: SafeCode::new("anthropic").expect("adapter"),
        expected: SafeCode::new(resolved.adapter_id.as_str()).expect("adapter"),
    };
    let adapter_evidence = vec![
        cookie_agent_protocol::ReplayDecision {
            history_index: 1,
            disposition: adapter_discard.clone(),
        },
        cookie_agent_protocol::ReplayDecision {
            history_index: 1,
            disposition: cookie_agent_protocol::ReplayDisposition::ReconstructedNormalizedHistory,
        },
        cookie_agent_protocol::ReplayDecision {
            history_index: 3,
            disposition: adapter_discard.clone(),
        },
        cookie_agent_protocol::ReplayDecision {
            history_index: 3,
            disposition: cookie_agent_protocol::ReplayDisposition::ReconstructedNormalizedHistory,
        },
    ];
    let other_model = ModelSelection {
        model: "other/model".parse().expect("model key"),
        variant: None,
    };
    let events = vec![
        event(
            session,
            1,
            first_run,
            EventPayload::ModelReplayEvaluated {
                base_attempt_id: None,
                attempt_id: AttemptId::new_v7(),
                resolved_model: resolved.clone(),
                ordered_decisions: adapter_evidence.clone(),
            },
        ),
        event(
            session,
            2,
            first_run,
            EventPayload::ModelReplayEvaluated {
                base_attempt_id: None,
                attempt_id: AttemptId::new_v7(),
                resolved_model: resolved.clone(),
                ordered_decisions: adapter_evidence,
            },
        ),
        event(
            session,
            3,
            first_run,
            EventPayload::ModelReplayEvaluated {
                base_attempt_id: None,
                attempt_id: AttemptId::new_v7(),
                resolved_model: resolved.clone(),
                ordered_decisions: vec![cookie_agent_protocol::ReplayDecision {
                    history_index: 5,
                    disposition:
                        cookie_agent_protocol::ReplayDisposition::DiscardedForeignModelSelection {
                            found: other_model,
                            expected: resolved.selection.clone(),
                        },
                }],
            },
        ),
        event(
            session,
            4,
            first_run,
            EventPayload::ModelReplayEvaluated {
                base_attempt_id: None,
                attempt_id: AttemptId::new_v7(),
                resolved_model: resolved.clone(),
                ordered_decisions: vec![cookie_agent_protocol::ReplayDecision {
                    history_index: 7,
                    disposition:
                        cookie_agent_protocol::ReplayDisposition::DiscardedForeignVariant {
                            found: Some(
                                cookie_agent_protocol::VariantId::new("foreign").expect("variant"),
                            ),
                            expected: None,
                        },
                }],
            },
        ),
        event(
            session,
            5,
            second_run,
            EventPayload::ModelReplayEvaluated {
                base_attempt_id: None,
                attempt_id: AttemptId::new_v7(),
                resolved_model: resolved,
                ordered_decisions: vec![cookie_agent_protocol::ReplayDecision {
                    history_index: 1,
                    disposition: adapter_discard,
                }],
            },
        ),
    ];

    let assert_projection = |store: &StateStore| {
        let projected = &store.sessions[&session].transcript;
        // A discard warns once per model switch: the second run on the
        // same model re-evaluates the same history and adds no warning.
        let warnings = projected
            .iter()
            .filter_map(|item| match item {
                TranscriptItem::Event {
                    level: crate::state::EventLevel::Warning,
                    text,
                    repeat,
                    ..
                } => Some((text.as_str(), *repeat)),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(warnings.len(), 3);
        let occurrences = |needle: &str| {
            warnings
                .iter()
                .filter(|(warning, _)| warning.contains(needle))
                .map(|(_, repeat)| *repeat)
                .collect::<Vec<_>>()
        };
        assert_eq!(occurrences("discarded foreign adapter"), [1]);
        assert_eq!(occurrences("other/model"), [1]);
        assert_eq!(occurrences("discarded foreign variant"), [1]);
        let reconstructions = projected
            .iter()
            .filter(|item| {
                matches!(
                    item,
                    TranscriptItem::Event {
                        level: crate::state::EventLevel::Debug,
                        text,
                        ..
                    } if text.contains("reconstructed normalized history")
                )
            })
            .count();
        assert_eq!(reconstructions, 4);
    };

    let mut live = StateStore::default();
    for event in events.clone() {
        assert!(live.apply_event(event));
    }
    assert_projection(&live);

    let mut reopened = StateStore::default();
    assert!(reopened.rebuild_session(session, 0, events));
    assert_projection(&reopened);
}

#[test]
fn replay_discards_warn_once_at_each_model_switch() {
    let session = SessionId::new_v7();
    let first = resolved_model(None);
    let second = resolved_model(Some("high"));
    let discard =
        |resolved: &cookie_agent_protocol::ResolvedModelRef| EventPayload::ModelReplayEvaluated {
            base_attempt_id: None,
            attempt_id: AttemptId::new_v7(),
            resolved_model: resolved.clone(),
            ordered_decisions: vec![cookie_agent_protocol::ReplayDecision {
                history_index: 3,
                disposition: cookie_agent_protocol::ReplayDisposition::DiscardedInvalidPayload {
                    reason: cookie_agent_protocol::SafeErrorMessage::new(
                        "replay artifact format is not supported",
                    )
                    .expect("reason"),
                },
            }],
        };
    // Each model takes two runs before the next switch: first → second →
    // first → second.
    let models = [
        &first, &first, &second, &second, &first, &first, &second, &second,
    ];
    let events = models
        .iter()
        .enumerate()
        .map(|(seq, resolved)| event(session, seq as u64 + 1, run_id(), discard(resolved)))
        .collect::<Vec<_>>();
    let mut store = StateStore::default();
    for event in events {
        assert!(store.apply_event(event));
    }
    let warned = store.sessions[&session]
        .transcript
        .iter()
        .filter_map(|item| match item {
            TranscriptItem::Event {
                level: EventLevel::Warning,
                text,
                repeat,
                ..
            } if text.contains("discarded invalid payload") => {
                Some((text.contains("high"), *repeat))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    // One warning per switch, none for the later run on the same model.
    // Identical warnings fold onto one row that moves down to the newest
    // occurrence, so each model's row counts the switches to it: two each,
    // not one per run (four each).
    assert_eq!(warned, [(false, 2), (true, 2)]);
}

#[tokio::test]
async fn descendant_warnings_aggregate_with_attribution_without_duplication() {
    let mut app = test_app().await;
    let root = SessionId::new_v7();
    let child = SessionId::new_v7();
    let child_meta = titled_meta(child, "child session", 1);
    app.tree = Some(SessionTree {
        session: titled_meta(root, "root session", 1),
        children: vec![SessionTree {
            session: child_meta.clone(),
            children: Vec::new(),
        }],
    });
    app.tree_root = Some(root);
    push_model_warning(&mut app.store, root, "root warning");
    push_model_warning(&mut app.store, child, "child warning");
    let warnings = app.descendant_events(root, EventLevel::Warning);
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].level, EventLevel::Warning);
    assert!(warnings[0].text.contains("child warning"));
    assert!(warnings[0].text.contains("child session"));
    assert!(
        warnings[0]
            .text
            .contains(&crate::ui::pickers::short_id(&child_meta))
    );
    // Debug/Info rows (the child's commit notice) never aggregate, even
    // when the filter shows them.
    assert_eq!(app.descendant_events(root, EventLevel::Debug), warnings);
    // An Error filter hides warnings.
    assert!(app.descendant_events(root, EventLevel::Error).is_empty());
    // The warning carries the durable time of the child's event row.
    let child_state = app.store.sessions.get(&child).expect("child session");
    let event_time = child_state
        .transcript
        .iter()
        .find_map(|item| match item {
            TranscriptItem::Event { .. } => child_state.item_time(item.id()),
            _ => None,
        })
        .expect("warning row time");
    assert_eq!(warnings[0].time, event_time);
}

/// The descendant rows' fingerprint follows what the rows show: a child
/// streaming its reply leaves it alone, a new warning changes it.
#[tokio::test]
async fn descendant_rows_key_ignores_a_streaming_child() {
    let mut app = test_app().await;
    let root = SessionId::new_v7();
    let child = SessionId::new_v7();
    app.tree = Some(SessionTree {
        session: titled_meta(root, "root session", 1),
        children: vec![SessionTree {
            session: titled_meta(child, "child session", 1),
            children: Vec::new(),
        }],
    });
    push_model_warning(&mut app.store, child, "child warning");
    let key = |app: &App| app.descendant_events_key(root, EventLevel::Warning);
    let before = key(&app);

    let run = run_id();
    let attempt = AttemptId::new_v7();
    assert!(
        app.store
            .apply_event(attempt_started(child, 3, run, attempt, None))
    );
    assert!(
        app.store
            .apply_event(text_delta(child, 4, run, attempt, "streaming words"))
    );
    assert_eq!(key(&app), before);

    assert!(app.store.apply_event(turn_committed(
        child,
        5,
        run,
        attempt,
        2,
        vec![text_part("streaming words")],
        vec!["second warning"],
        None,
    )));
    assert_ne!(key(&app), before);
}

/// A descendant row rendered for one splice is reused by the next, and
/// rendered again once what it shows changes.
#[test]
fn spliced_rows_rerender_when_their_text_changes() {
    let state = crate::state::SessionState::default();
    let lines = vec![Line::from("system")];
    let session = SessionId::new_v7();
    let row = |text: &str| DescendantEvent {
        time: Timestamp::new(1, 0).unwrap(),
        session,
        item: 7,
        level: EventLevel::Warning,
        text: text.to_owned(),
        repeat: 1,
    };
    let mut rows = EventRowLayouts::new();
    let splice = |events: &[DescendantEvent], rows: &mut EventRowLayouts| {
        App::splice_descendant_events(
            &lines,
            &[],
            &[],
            &state,
            events,
            None,
            80,
            &Theme::default(),
            &crate::state::ModelDisplayNames::default(),
            rows,
        )
        .materialize(&lines)
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
    };
    let first = splice(&[row("first text")], &mut rows);
    assert!(first.contains("first text"));
    assert_eq!(splice(&[row("first text")], &mut rows), first);
    assert_eq!(rows.len(), 1);
    let second = splice(&[row("second text")], &mut rows);
    assert!(second.contains("second text") && !second.contains("first text"));
}

#[test]
fn item_times_are_durable_and_replay_deterministic() {
    let session = SessionId::new_v7();
    let run = run_id();
    let first = AttemptId::new_v7();
    let second = AttemptId::new_v7();
    let events = || {
        vec![
            attempt_started(session, 1, run, first, None),
            text_delta(session, 2, run, first, "one"),
            turn_committed(
                session,
                3,
                run,
                first,
                1,
                vec![text_part("one")],
                Vec::new(),
                None,
            ),
            attempt_started(session, 4, run, second, None),
            turn_committed(
                session,
                5,
                run,
                second,
                2,
                vec![text_part("two")],
                Vec::new(),
                None,
            ),
        ]
    };
    let mut timed = events();
    for stored in &mut timed {
        stored.timestamp = Timestamp::new(stored.seq as i64, 0).unwrap();
    }
    let mut store = StateStore::default();
    for event in timed {
        assert!(store.apply_event(event));
    }
    let state = store.sessions.get(&session).expect("session");
    let ids = || {
        state
            .transcript
            .iter()
            .map(|item| item.id())
            .collect::<Vec<_>>()
    };
    let times = || {
        ids()
            .into_iter()
            .map(|id| state.item_time(id))
            .collect::<Vec<_>>()
    };
    // Three rows: the assistant block opened eagerly at attempt start,
    // then one info event row per committed turn.
    assert_eq!(times().len(), 3);
    // The recorded times are exactly the event timestamps of their
    // creating events, in push order.
    let expected = [
        Timestamp::new(1, 0).unwrap(),
        Timestamp::new(3, 0).unwrap(),
        Timestamp::new(5, 0).unwrap(),
    ]
    .map(Some);
    assert_eq!(times(), expected);
    // Re-reducing the identical event log reproduces identical times.
    let mut replay = events();
    for stored in &mut replay {
        stored.timestamp = Timestamp::new(stored.seq as i64, 0).unwrap();
    }
    let mut replay_store = StateStore::default();
    for event in replay {
        assert!(replay_store.apply_event(event));
    }
    let replay_state = replay_store.sessions.get(&session).expect("session");
    let replay_times = replay_state
        .transcript
        .iter()
        .map(|item| replay_state.item_time(item.id()))
        .collect::<Vec<_>>();
    assert_eq!(replay_times, times());
}

#[test]
fn descendant_warnings_splice_at_chronological_position() {
    let session = SessionId::new_v7();
    let run = run_id();
    let first = AttemptId::new_v7();
    let second = AttemptId::new_v7();
    let mut events = vec![
        attempt_started(session, 1, run, first, None),
        turn_committed(
            session,
            2,
            run,
            first,
            1,
            vec![text_part("first answer")],
            Vec::new(),
            None,
        ),
        attempt_started(session, 3, run, second, None),
        turn_committed(
            session,
            4,
            run,
            second,
            2,
            vec![text_part("second answer")],
            Vec::new(),
            None,
        ),
    ];
    for stored in &mut events {
        stored.timestamp = Timestamp::new(stored.seq as i64, 0).unwrap();
    }
    let mut store = StateStore::default();
    for event in events {
        assert!(store.apply_event(event));
    }
    let state = store.sessions.get(&session).expect("session");
    // Synthetic layout matching the three-item transcript (times
    // [1, 3, 5]): a system row, then one separator + content row per
    // item.
    let item_count = state.transcript.len();
    assert_eq!(item_count, 3);
    let mut lines = vec![Line::from("system")];
    let mut offsets = Vec::new();
    for index in 0..item_count {
        offsets.push(ItemAssemblyOffset {
            lines: lines.len(),
            regions: 0,
            user_regions: 0,
        });
        lines.push(Line::default());
        lines.push(Line::from(format!("item {index}")));
    }
    let row = |second: i64, text: &str| DescendantEvent {
        time: Timestamp::new(second, 0).unwrap(),
        session: SessionId::new_v7(),
        item: second as u64,
        level: EventLevel::Warning,
        text: text.to_owned(),
        repeat: 1,
    };
    let warnings = vec![
        row(0, "early warning"),
        row(3, "mid warning"),
        row(9, "late warning"),
    ];
    // No cached item layouts: every item is one segment at its own time.
    let spliced_rows = App::splice_descendant_events(
        &lines,
        &[],
        &offsets,
        state,
        &warnings,
        None,
        80,
        &Theme::default(),
        &crate::state::ModelDisplayNames::default(),
        &mut EventRowLayouts::new(),
    );
    let spliced = spliced_rows.materialize(&lines);
    let shifts = &spliced_rows.shifts;
    // Reading through the splice agrees with the copied-out lines.
    for (index, line) in spliced.iter().enumerate() {
        assert_eq!(spliced_rows.line(&lines, index), Some(line));
    }
    assert_eq!(spliced_rows.line(&lines, spliced.len()), None);
    let text_of = |line: &Line<'_>| {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>()
    };
    let position = |needle: &str| {
        spliced
            .iter()
            .position(|line| text_of(line).contains(needle))
            .unwrap_or_else(|| panic!("{needle} rendered"))
    };
    // Early warning: after the system prompt, before the first item.
    assert!(position("system") < position("early warning"));
    assert!(position("early warning") < position("item 0"));
    // Mid warning: anchored at item 1 (time 3), before item 2 (time 5).
    assert!(position("item 1") < position("mid warning"));
    assert!(position("mid warning") < position("item 2"));
    // Late warning: after the last item.
    assert!(position("item 2") < position("late warning"));
    // The early warning block is preceded by the one-blank-row rhythm
    // (the block's badge row leads its text row).
    let system = position("system");
    let early = position("early warning");
    assert!(
        spliced[system..early]
            .iter()
            .any(|line| text_of(line).trim().is_empty())
    );
    // Splice shift map: original position → inserted line count.
    assert_eq!(
        shifts
            .iter()
            .map(|(position, _)| *position)
            .collect::<Vec<_>>(),
        [1, 5, 7]
    );
    assert!(shifts.iter().all(|(_, inserted)| *inserted > 0));
    // Empty warnings leave the layout untouched.
    let untouched = App::splice_descendant_events(
        &lines,
        &[],
        &offsets,
        state,
        &[],
        None,
        80,
        &Theme::default(),
        &crate::state::ModelDisplayNames::default(),
        &mut EventRowLayouts::new(),
    );
    assert_eq!(untouched.materialize(&lines), lines);
    assert!(untouched.shifts.is_empty());
}

#[tokio::test]
async fn descendant_warning_never_mutates_the_viewed_projection() {
    let mut app = test_app().await;
    let root = SessionId::new_v7();
    let child = SessionId::new_v7();
    app.tree = Some(SessionTree {
        session: titled_meta(root, "root session", 1),
        children: vec![SessionTree {
            session: titled_meta(child, "child session", 1),
            children: Vec::new(),
        }],
    });
    app.tree_root = Some(root);
    app.selected = Some(root);
    let root_run = run_id();
    let first = AttemptId::new_v7();
    let root_events = vec![
        attempt_started(root, 1, root_run, first, None),
        text_delta(root, 2, root_run, first, "one"),
        text_delta(root, 3, root_run, first, " two"),
        turn_committed(
            root,
            4,
            root_run,
            first,
            1,
            vec![text_part("one two")],
            Vec::new(),
            None,
        ),
    ];
    // The viewed session streams; a descendant warning lands mid-block.
    for event in &root_events[..2] {
        app.handle_delivery(live_event(event.clone())).await;
    }
    let child_run = run_id();
    let child_attempt = AttemptId::new_v7();
    for event in [
        attempt_started(child, 1, child_run, child_attempt, None),
        turn_committed(
            child,
            2,
            child_run,
            child_attempt,
            1,
            Vec::new(),
            vec!["child warning"],
            None,
        ),
    ] {
        app.handle_delivery(live_event(event)).await;
    }
    for event in &root_events[2..] {
        app.handle_delivery(live_event(event.clone())).await;
    }
    // The viewed projection is exactly what its own log reduces to: a replay
    // (which never interleaves the child) could not reproduce anything else.
    // The warning is placed at render time instead.
    let mut replay = StateStore::default();
    for event in root_events {
        assert!(replay.apply_event(event));
    }
    let live = app.store.sessions.get(&root).expect("root session");
    let replayed = replay.sessions.get(&root).expect("replayed root");
    assert_eq!(transcript_shape(live), transcript_shape(replayed));
    assert_eq!(assistant_items(live).len(), 1);
    let warnings = app.descendant_events(root, EventLevel::Warning);
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].text.contains("child warning"));
}

#[test]
fn tool_output_expansion_invalidates_the_layout_cache() {
    let state = excerpt_tool_state("src/main.rs", 1, &["value"; 70]);
    let call_id = read_tool_id(&state);
    let session = SessionId::new_v7();
    let theme = Theme::default();
    let highlighter = crate::markdown::SyntectHighlighter::default();
    let mut cache = LayoutCache::default();
    let mut expanded = HashSet::from([BlockId::Tool(call_id)]);
    assert!(!ensure_cached_transcript_layout(
        &mut cache,
        session,
        &state,
        None,
        Some(&expanded),
        80,
        &theme,
        &highlighter,
        crate::state::EventLevel::Debug,
        0,
        &crate::state::ModelDisplayNames::default(),
    ));
    let passes = cache.item_layout_passes;
    let collapsed = snapshot_lines(&cache.layout.lines.to_vec());

    expanded.insert(tool_output_id(call_id, ToolOutputSection::Detail));
    assert!(!ensure_cached_transcript_layout(
        &mut cache,
        session,
        &state,
        None,
        Some(&expanded),
        80,
        &theme,
        &highlighter,
        crate::state::EventLevel::Debug,
        0,
        &crate::state::ModelDisplayNames::default(),
    ));
    assert_eq!(cache.item_layout_passes, passes + 1);
    assert_ne!(snapshot_lines(&cache.layout.lines.to_vec()), collapsed);
}

#[test]
fn child_layout_cache_recomputes_only_the_changed_assistant_segment() {
    let state = assistant_state(vec![
        AssistantChild::Thinking {
            id: 1,
            version: 0,
            text: "stable thought".into(),
        },
        AssistantChild::Text {
            id: 2,
            version: 0,
            markdown: MarkdownDocument::new("stable text".into()),
        },
    ]);
    let mut cache = LayoutCache::default();
    let session = SessionId::new_v7();
    let theme = Theme::default();
    let highlighter = crate::markdown::SyntectHighlighter::default();
    ensure_cached_transcript_layout(
        &mut cache,
        session,
        &state,
        None,
        None,
        60,
        &theme,
        &highlighter,
        crate::state::EventLevel::Debug,
        0,
        &crate::state::ModelDisplayNames::default(),
    );
    let passes = cache.assistant_part_layout_passes;
    assert_eq!(passes, 2);
    let item_passes = cache.item_layout_passes;
    let assembly_passes = cache.item_assembly_passes;
    let line_count = cache.layout.lines.len();
    let chunks = cache.layout.lines.chunks().to_vec();
    // A cache hit for the identical projection recomputes nothing.
    ensure_cached_transcript_layout(
        &mut cache,
        session,
        &state,
        None,
        None,
        60,
        &theme,
        &highlighter,
        crate::state::EventLevel::Debug,
        0,
        &crate::state::ModelDisplayNames::default(),
    );
    assert_eq!(cache.assistant_part_layout_passes, passes);
    assert_eq!(cache.item_layout_passes, item_passes);
    assert_eq!(cache.item_assembly_passes, assembly_passes);
    assert_eq!(cache.layout.lines.len(), line_count);
    assert_eq!(cache.layout.lines.chunks().len(), chunks.len());
    assert!(
        cache
            .layout
            .lines
            .chunks()
            .iter()
            .zip(&chunks)
            .all(|(now, before)| std::sync::Arc::ptr_eq(now, before))
    );
    // A version bump on one child (and its owning item, exactly as the
    // reducer maintains) recomputes only that child.
    let mut changed = state;
    if let TranscriptItem::Assistant {
        version: item_version,
        children,
        ..
    } = &mut changed.transcript[0]
    {
        *item_version = 1;
        if let AssistantChild::Text { version, .. } = &mut children[1] {
            *version = 1;
        }
    }
    ensure_cached_transcript_layout(
        &mut cache,
        session,
        &changed,
        None,
        None,
        60,
        &theme,
        &highlighter,
        crate::state::EventLevel::Debug,
        0,
        &crate::state::ModelDisplayNames::default(),
    );
    assert_eq!(cache.assistant_part_layout_passes, passes + 1);
}

#[test]
fn toggling_a_tool_while_text_streams_in_the_same_item_relayouts_the_tool() {
    let session = SessionId::new_v7();
    let run = run_id();
    let first = AttemptId::new_v7();
    let second = AttemptId::new_v7();
    let call_id = ToolCallId::new_v7();
    let mut store = StateStore::default();
    for event in [
        user_input(session, 1, run, "run it"),
        attempt_started(session, 2, run, first, None),
        turn_committed(
            session,
            3,
            run,
            first,
            3,
            vec![tool_part("call-1")],
            Vec::new(),
            None,
        ),
        tool_started(session, 4, run, call_id, 3, "call-1"),
        attempt_started(session, 5, run, second, None),
        text_delta(session, 6, run, second, "streaming"),
    ] {
        assert!(store.apply_event(event));
    }
    let theme = Theme::default();
    let highlighter = crate::markdown::SyntectHighlighter::default();
    let layout = |cache: &mut LayoutCache, store: &StateStore, expanded: &HashSet<BlockId>| {
        ensure_cached_transcript_layout(
            cache,
            session,
            &store.sessions[&session],
            None,
            Some(expanded),
            60,
            &theme,
            &highlighter,
            crate::state::EventLevel::Debug,
            0,
            &crate::state::ModelDisplayNames::default(),
        );
    };
    let mut cache = LayoutCache::default();
    layout(&mut cache, &store, &HashSet::new());

    // The click and the next streamed delta land in the same frame.
    let expanded = HashSet::from([BlockId::Tool(call_id)]);
    assert!(store.apply_event(text_delta(session, 7, run, second, " tail")));
    layout(&mut cache, &store, &expanded);

    let mut fresh = LayoutCache::default();
    layout(&mut fresh, &store, &expanded);
    assert_eq!(
        snapshot_lines(&cache.layout.lines.to_vec()),
        snapshot_lines(&fresh.layout.lines.to_vec())
    );
}

#[test]
fn streaming_delta_reassembles_only_the_tail_item() {
    let session = SessionId::new_v7();
    let run = run_id();
    let attempt = AttemptId::new_v7();
    let mut store = StateStore::default();
    for event in [
        user_input(session, 1, run, "stable user message"),
        attempt_started(session, 2, run, attempt, None),
        reasoning_delta(session, 3, run, attempt, "stable thought"),
        text_delta(session, 4, run, attempt, "streaming"),
    ] {
        assert!(store.apply_event(event));
    }
    let mut cache = LayoutCache::default();
    let theme = Theme::default();
    let highlighter = crate::markdown::SyntectHighlighter::default();
    ensure_cached_transcript_layout(
        &mut cache,
        session,
        &store.sessions[&session],
        None,
        None,
        60,
        &theme,
        &highlighter,
        crate::state::EventLevel::Debug,
        0,
        &crate::state::ModelDisplayNames::default(),
    );
    assert_eq!(cache.item_offsets.len(), 2);
    let tail_offset = cache.item_offsets[1];
    let clean_prefix = cache.layout.lines.to_vec()[..tail_offset.lines].to_vec();
    let item_passes = cache.item_layout_passes;
    let assembly_passes = cache.item_assembly_passes;
    let part_passes = cache.assistant_part_layout_passes;
    // Header, thinking, the gutter row before prose, then the streaming text.
    let item_chunks = cache.items[1].layout.lines.chunks().to_vec();
    assert_eq!(item_chunks.len(), 4);

    assert!(store.apply_event(text_delta(session, 5, run, attempt, " tail")));
    ensure_cached_transcript_layout(
        &mut cache,
        session,
        &store.sessions[&session],
        None,
        None,
        60,
        &theme,
        &highlighter,
        crate::state::EventLevel::Debug,
        0,
        &crate::state::ModelDisplayNames::default(),
    );

    // Only the tail item re-assembles, and of its parts only the
    // streaming text re-renders; the settled rows are shared, not copied.
    assert_eq!(cache.item_layout_passes, item_passes + 1);
    assert_eq!(cache.item_assembly_passes, assembly_passes + 1);
    assert_eq!(cache.assistant_part_layout_passes, part_passes + 1);
    assert_eq!(cache.item_offsets[1], tail_offset);
    assert_eq!(
        cache.layout.lines.to_vec()[..tail_offset.lines],
        clean_prefix
    );
    let now = cache.items[1].layout.lines.chunks();
    assert!(std::sync::Arc::ptr_eq(&now[1], &item_chunks[1]));
    assert!(!std::sync::Arc::ptr_eq(&now[3], &item_chunks[3]));
    assert!(snapshot_lines(&cache.layout.lines.to_vec()).contains("streaming tail"));
}

#[test]
fn canonical_parallel_ownership_preserves_content_index_order() {
    let (store, session, first, second) = parallel_tools_state();
    let state = &store.sessions[&session];
    let TranscriptItem::Assistant { children, .. } = state
        .transcript
        .iter()
        .find(|item| matches!(item, TranscriptItem::Assistant { .. }))
        .expect("assistant item")
    else {
        panic!("assistant item")
    };
    let rendered_kinds = children
        .iter()
        .map(|child| match child {
            AssistantChild::Text { .. } => "text",
            AssistantChild::Thinking { .. } => "thinking",
            AssistantChild::Tool { call_id } if *call_id == first => "tool-a",
            AssistantChild::Tool { call_id } if *call_id == second => "tool-b",
            AssistantChild::Tool { .. } => "tool",
            AssistantChild::Attribution { .. } => "attribution",
            AssistantChild::CommittedTool { .. } => "placeholder",
            AssistantChild::MediaFile { .. } => "media",
            AssistantChild::Notice { .. } => "notice",
        })
        .collect::<Vec<_>>();
    assert_eq!(
        rendered_kinds,
        vec!["text", "tool-a", "thinking", "tool-b"],
        "children stay in committed content order"
    );
    let tool_a = &state.tools[&first];
    let tool_b = &state.tools[&second];
    assert_eq!(tool_a.compact_title(), "bash sleep 2");
    assert_eq!(tool_a.status, ToolStatus::Running);
    assert_eq!(tool_b.compact_title(), "read src/lib.rs");
    assert_eq!(tool_b.status, ToolStatus::Completed);
}

#[test]
fn parallel_tools_show_in_order_and_fit_every_width() {
    let (store, session, _, _) = parallel_tools_state();
    let state = &store.sessions[&session];
    for width in [24u16, 48, 96] {
        let layout = transcript_layout_with_level(
            state,
            None,
            width,
            &Theme::default(),
            &crate::markdown::SyntectHighlighter::default(),
            crate::state::EventLevel::Error,
        );
        let rendered = snapshot_lines(&layout.lines);
        for line in rendered.lines() {
            assert!(
                UnicodeWidthStr::width(line) <= usize::from(width),
                "wider than {width}: {line:?}"
            );
        }
        let bash = rendered.find("bash sleep 2").expect("the running call");
        let read = rendered.find("read src/lib.rs").expect("the finished call");
        assert!(bash < read, "{rendered}");
    }
}

#[test]
fn parallel_tools_expanded_hit_regions_track_each_tool() {
    let (store, session, first, second) = parallel_tools_state();
    let state = &store.sessions[&session];
    let expanded = std::collections::HashSet::from([
        BlockId::Tool(first),
        BlockId::Tool(second),
        BlockId::Thinking(6),
    ]);
    let layout = transcript_layout_with_level(
        state,
        Some(&expanded),
        60,
        &Theme::default(),
        &crate::markdown::SyntectHighlighter::default(),
        crate::state::EventLevel::Error,
    );
    // Tool and thinking rows are expanded. This synthetic log has no
    // RunStarted event, so it has no pinned system prompt.
    let rendered = snapshot_lines(&layout.lines);
    assert_eq!(rendered.matches('▸').count(), 0);
    assert_eq!(rendered.matches('▾').count(), 3);
    assert!(
        rendered.contains("arguments: {\"command\":\"sleep 2\"}") || rendered.contains("sleep 2")
    );
    let tool_regions = layout
        .regions
        .iter()
        .filter(|region| matches!(region.id, BlockId::Tool(_)))
        .count();
    assert_eq!(tool_regions, 2);
    // Each call's region starts at its own header row.
    for (call, title) in [(first, "bash sleep 2"), (second, "read src/lib.rs")] {
        let region = layout
            .regions
            .iter()
            .find(|region| region.id == BlockId::Tool(call))
            .expect("the call's region");
        assert!(
            layout.lines[region.start_line].to_string().contains(title),
            "{rendered}"
        );
    }
}

#[test]
fn cancelled_and_interrupted_tools_render_distinct_concise_markers() {
    let call_cancelled = ToolCallId::new_v7();
    let call_interrupted = ToolCallId::new_v7();
    let mut state = assistant_state(vec![
        AssistantChild::Tool {
            call_id: call_cancelled,
        },
        AssistantChild::Tool {
            call_id: call_interrupted,
        },
    ]);
    for (call_id, status) in [
        (call_cancelled, ToolStatus::Cancelled),
        (call_interrupted, ToolStatus::Interrupted),
    ] {
        state.tools.insert(
            call_id,
            tool_state(
                call_id,
                builtin_presentation("bash", Some("make")),
                status,
                Vec::new(),
            ),
        );
    }
    let rendered = snapshot_lines(&transcript_layout(&state, None, 60).lines);
    assert!(rendered.contains("💻 ▸ bash make cancelled"));
    assert!(rendered.contains("💻 ▸ bash make interrupted"));
    assert!(!rendered.contains("failed"));
    assert!(!rendered.contains("COMPLETED"));
}

#[test]
fn running_tool_updates_rerender_only_the_tool_row() {
    let session = SessionId::new_v7();
    let run = run_id();
    let attempt = AttemptId::new_v7();
    let call_id = ToolCallId::new_v7();
    let mut store = StateStore::default();
    for event in [
        user_input(session, 1, run, "build it"),
        attempt_started(session, 2, run, attempt, None),
        turn_committed(
            session,
            3,
            run,
            attempt,
            3,
            vec![text_part("building now"), tool_part("call-1")],
            Vec::new(),
            None,
        ),
        tool_started_at(session, 4, run, call_id, 3, "call-1", 1, "call-1", None),
    ] {
        assert!(store.apply_event(event));
    }
    let theme = Theme::default();
    let highlighter = crate::markdown::SyntectHighlighter::default();
    let layout = |cache: &mut LayoutCache, store: &StateStore, clock: u8| {
        ensure_cached_transcript_layout(
            cache,
            session,
            &store.sessions[&session],
            None,
            None,
            60,
            &theme,
            &highlighter,
            crate::state::EventLevel::Debug,
            clock,
            &crate::state::ModelDisplayNames::default(),
        );
    };
    let assistant_chunks = |cache: &LayoutCache| cache.items[1].layout.lines.chunks().to_vec();
    let mut cache = LayoutCache::default();
    layout(&mut cache, &store, 0);
    // Header, the reply, the gutter row after prose, then the tool row.
    let before = assistant_chunks(&cache);
    assert_eq!(before.len(), 4);
    let part_passes = cache.assistant_part_layout_passes;

    assert!(
        store.apply_event(event(
            session,
            5,
            run,
            EventPayload::ToolCallProgress {
                tool_call_id: call_id,
                message: cookie_agent_protocol::SafeDisplayText::new("bash stdout").unwrap(),
                display: Some(
                    cookie_agent_protocol::DisplayDelta::Append {
                        index: 0,
                        text: "compiling\n".into(),
                        stream: None
                    }
                    .into()
                ),
            },
        ))
    );
    layout(&mut cache, &store, 0);
    let progressed = assistant_chunks(&cache);
    assert!(std::sync::Arc::ptr_eq(&progressed[1], &before[1]));
    assert!(!std::sync::Arc::ptr_eq(&progressed[3], &before[3]));

    // The running marker animates the tool row alone.
    layout(&mut cache, &store, 2);
    let animated = assistant_chunks(&cache);
    assert!(std::sync::Arc::ptr_eq(&animated[1], &before[1]));
    assert!(!std::sync::Arc::ptr_eq(&animated[3], &progressed[3]));
    assert_eq!(cache.assistant_part_layout_passes, part_passes);

    let mut fresh = LayoutCache::default();
    layout(&mut fresh, &store, 2);
    assert_eq!(cache.layout.lines.to_vec(), fresh.layout.lines.to_vec());
}

#[test]
fn streaming_reply_rewraps_only_its_open_block() {
    let session = SessionId::new_v7();
    let run = run_id();
    let attempt = AttemptId::new_v7();
    let mut store = StateStore::default();
    for event in [
        user_input(session, 1, run, "write two paragraphs"),
        attempt_started(session, 2, run, attempt, None),
        text_delta(session, 3, run, attempt, "settled paragraph\n\nopen"),
    ] {
        assert!(store.apply_event(event));
    }
    let theme = Theme::default();
    let highlighter = crate::markdown::SyntectHighlighter::default();
    let layout = |cache: &mut LayoutCache, store: &StateStore| {
        ensure_cached_transcript_layout(
            cache,
            session,
            &store.sessions[&session],
            None,
            None,
            60,
            &theme,
            &highlighter,
            crate::state::EventLevel::Debug,
            0,
            &crate::state::ModelDisplayNames::default(),
        );
    };
    let reply_chunks = |cache: &LayoutCache| {
        let mut parts = cache.assistant_parts.values();
        let part = parts.next().expect("one reply part");
        assert!(parts.next().is_none());
        part.lines.chunks().to_vec()
    };
    let mut cache = LayoutCache::default();
    layout(&mut cache, &store);
    // The settled paragraph, the blank row between blocks, the open one.
    let before = reply_chunks(&cache);
    assert_eq!(before.len(), 3);

    assert!(store.apply_event(text_delta(session, 4, run, attempt, " paragraph")));
    layout(&mut cache, &store);
    let after = reply_chunks(&cache);
    assert!(std::sync::Arc::ptr_eq(&after[0], &before[0]));
    assert!(!std::sync::Arc::ptr_eq(&after[2], &before[2]));

    let mut fresh = LayoutCache::default();
    layout(&mut fresh, &store);
    assert_eq!(cache.layout.lines.to_vec(), fresh.layout.lines.to_vec());
    assert!(snapshot_lines(&cache.layout.lines.to_vec()).contains("open paragraph"));
}

#[test]
fn moving_a_row_to_the_end_relayouts_only_that_row() {
    let mut state = crate::state::SessionState::default();
    for id in 1..=5 {
        let mut item = if id == 2 {
            TranscriptItem::internal("repeated warning")
        } else {
            TranscriptItem::user(format!("message {id}"))
        };
        match &mut item {
            TranscriptItem::User { id: item_id, .. }
            | TranscriptItem::Event { id: item_id, .. } => *item_id = id,
            _ => unreachable!("fixture items"),
        }
        state.transcript.push(item);
    }
    let session = SessionId::new_v7();
    let theme = Theme::default();
    let highlighter = crate::markdown::SyntectHighlighter::default();
    let layout = |cache: &mut LayoutCache, state: &crate::state::SessionState| {
        ensure_cached_transcript_layout(
            cache,
            session,
            state,
            None,
            None,
            60,
            &theme,
            &highlighter,
            crate::state::EventLevel::Debug,
            0,
            &crate::state::ModelDisplayNames::default(),
        );
    };
    let mut cache = LayoutCache::default();
    layout(&mut cache, &state);
    let passes = cache.item_layout_passes;

    // Folding a repeat moves the row to the end and bumps it, as the
    // reducer does.
    state.transcript[1..].rotate_left(1);
    if let TranscriptItem::Event {
        version, repeat, ..
    } = state.transcript.last_mut().expect("moved row")
    {
        *version += 1;
        *repeat += 1;
    }
    layout(&mut cache, &state);
    assert_eq!(cache.item_layout_passes, passes + 1);

    let mut fresh = LayoutCache::default();
    layout(&mut fresh, &state);
    assert_eq!(cache.layout.lines.to_vec(), fresh.layout.lines.to_vec());
    assert_eq!(cache.layout.regions, fresh.layout.regions);
    assert_eq!(cache.layout.user_regions, fresh.layout.user_regions);
}

#[tokio::test]
async fn returning_to_a_recent_session_reuses_its_layout() {
    let mut app = test_app().await;
    let sessions = (0..3).map(|_| SessionId::new_v7()).collect::<Vec<_>>();
    for (index, session) in sessions.iter().enumerate() {
        let mut state = crate::state::SessionState::default();
        state
            .transcript
            .push(TranscriptItem::user(format!("message in session {index}")));
        app.store.sessions.insert(*session, state);
    }
    let mut chunks = Vec::new();
    for session in &sessions {
        app.selected = Some(*session);
        let rows = frame_rows(&mut app, 80, 24);
        chunks.push(app.layout_cache.layout.lines.chunks().to_vec());
        assert!(rows.iter().any(|row| row.contains("message in session")));
    }
    app.selected = Some(sessions[0]);
    let rows = frame_rows(&mut app, 80, 24);
    assert!(rows.iter().any(|row| row.contains("message in session 0")));
    // The very rows laid out on the first visit, not a fresh layout.
    let now = app.layout_cache.layout.lines.chunks();
    assert_eq!(now.len(), chunks[0].len());
    assert!(
        now.iter()
            .zip(&chunks[0])
            .all(|(now, then)| std::sync::Arc::ptr_eq(now, then))
    );
}

/// Parked layout caches go oldest first, once there are more than the
/// count allows or together they hold more rows than the row budget.
#[test]
fn parked_layouts_are_evicted_oldest_first_by_count_and_rows() {
    let parked_with = |rows: &[usize]| {
        rows.iter()
            .map(|rows| {
                let mut cache = LayoutCache::default();
                cache
                    .layout
                    .lines
                    .push_chunk(vec![ratatui::text::Line::default(); *rows].into());
                cache
            })
            .collect::<Vec<_>>()
    };
    let rows = |caches: &[LayoutCache]| {
        caches
            .iter()
            .map(|cache| cache.layout.lines.len())
            .collect::<Vec<_>>()
    };

    let mut parked = parked_with(&[1, 2, 3]);
    assert!(evict_parked_layouts(&mut parked, 3, 6).is_empty());
    assert_eq!(rows(&parked), [1, 2, 3]);

    let mut parked = parked_with(&[1, 2, 3, 4]);
    assert_eq!(rows(&evict_parked_layouts(&mut parked, 3, 100)), [1]);
    assert_eq!(rows(&parked), [2, 3, 4]);

    let mut parked = parked_with(&[5, 2, 3]);
    assert_eq!(rows(&evict_parked_layouts(&mut parked, 3, 5)), [5]);
    assert_eq!(rows(&parked), [2, 3]);

    // A layout bigger than the whole budget is not kept either.
    let mut parked = parked_with(&[1, 9]);
    assert_eq!(rows(&evict_parked_layouts(&mut parked, 3, 5)), [1, 9]);
    assert!(parked.is_empty());
}

#[tokio::test]
async fn a_resize_burst_keeps_the_layout_width_until_it_pauses() {
    let (mut app, _session, _run) = app_with_active_run().await;
    let laid_out = |app: &App| app.layout_cache.key.map(|key| key.width);
    frame_rows(&mut app, 100, 30);
    let wide = laid_out(&app);
    // The burst's first resize lays out at once...
    let now = std::time::Instant::now();
    app.resize_settle.resized(now);
    frame_rows(&mut app, 90, 30);
    let first = laid_out(&app);
    assert_ne!(first, wide);
    // ...the ones after it keep that layout...
    app.resize_settle.resized(now);
    assert!(app.resize_settle.settles_in(now).is_some());
    frame_rows(&mut app, 70, 30);
    assert_eq!(laid_out(&app), first);
    // ...until the burst pauses.
    let earlier = now - RESIZE_SETTLE * 2;
    app.resize_settle = ResizeSettle::default();
    app.resize_settle.resized(earlier);
    app.resize_settle.resized(earlier + RESIZE_SETTLE / 4);
    assert_eq!(app.resize_settle.settles_in(now), None);
    frame_rows(&mut app, 70, 30);
    assert_ne!(laid_out(&app), first);
    assert!(laid_out(&app) < first);
}
