use cookie_agent_protocol::{Open, ProviderItemId, RunOutcome};
use oven_sdk::{AssistantPart, ContentValue, ToolContent};
use serde_json::json;

use super::*;
use crate::{
    ArtifactRouter,
    model_history::{HistoryError, assemble_model_context_with},
};

const WIRE_SOURCE: &str = "upstream/source-v2";
const WIRE_TARGET: &str = "upstream/target-v3";
const WIRE_KEY: &str = "cookie_agent.wire_model_id";
const SOURCE_KEY: &str = "cookie_agent.replay_source_wire_model_id";

fn with_wire_model(mut binding: FrozenModelBinding, wire: &str) -> FrozenModelBinding {
    binding
        .descriptor
        .provider_metadata
        .insert(WIRE_KEY.into(), json!(wire));
    binding
}

fn model_turn(
    run: RunId,
    binding: &FrozenModelBinding,
    seq: u64,
    turn: PersistedModelTurn,
) -> StoredEvent {
    event(
        seq,
        run,
        EventPayload::ModelTurnCommitted {
            attempt_id: cookie_agent_protocol::AttemptId::new_v7(),
            model_turn_seq: seq - 1,
            resolved_model: wire_model(binding),
            input_through_seq: seq - 1,
            turn,
            warnings: vec![],
            prefix_fingerprint: None,
        },
    )
}

fn artifact(binding: &FrozenModelBinding, items: serde_json::Value) -> NativeReplayArtifact {
    let origin = wire_model(binding);
    NativeReplayArtifact::new(
        SafeCode::new(binding.descriptor.adapter_id.as_str()).unwrap(),
        origin.selection_fingerprint,
        NativeContextScope {
            provider_id: origin.provider_id,
            model_id: origin.model_id,
            resource_id: SafeDisplayText::new("source-resource").unwrap(),
        },
        json!({
            "format": "oven.openai.responses.output.v1", "items": items,
            "store": false, "status": "completed", "incomplete_details": null,
        }),
    )
    .unwrap()
}

fn finish_run(seq: u64, run: RunId) -> StoredEvent {
    event(
        seq,
        run,
        EventPayload::RunFinished {
            outcome: Open::Known(RunOutcome::Completed {
                final_text: None,
                silent: false,
            }),
        },
    )
}

fn completed_call_log(binding: &FrozenModelBinding) -> Vec<StoredEvent> {
    let run = RunId::new_v7();
    let tool_call_id = ToolCallId::new_v7();
    let owner = AssistantToolCallRef {
        model_turn_seq: 1,
        content_index: 3,
        model_call_id: ModelCallId::new("call_read").unwrap(),
        provider_item_id: Some(ProviderItemId::new("fc_old").unwrap()),
    };
    let text = |text: &str| PersistedAssistantPart::Text {
        text: text.into(),
        metadata: None,
    };
    let msg = |id: &str, text: &str| {
        json!({
            "type":"message","id":id,"role":"assistant","content":[{"type":"output_text","text":text}],
        })
    };
    let private = "opaque-secret";
    let digest = Sha256Digest::of_bytes(private.as_bytes());
    let turn = PersistedModelTurn {
        content: vec![
            text("before tool"),
            PersistedAssistantPart::Reasoning {
                text: "hidden plan".into(),
                metadata: None,
            },
            PersistedAssistantPart::Custom {
                kind: SafeCode::new("openai.responses.reasoning_continuation").unwrap(),
                data: json!({"item_id":"rs_old","encrypted_sha256":digest}),
                metadata: None,
            },
            PersistedAssistantPart::ToolCall {
                id: owner.model_call_id.clone(),
                provider_item_id: owner.provider_item_id.clone(),
                name: SafeCode::new("read").unwrap(),
                input: json!({"path":"README.md"}),
                raw_input: Some(r#"{ "path": "README.md" }"#.into()),
                metadata: None,
            },
            text("after tool"),
        ],
        provider_options: BTreeMap::new(),
        finish_reason: ModelFinishReason::ToolCalls,
        usage: Usage::default(),
        response_metadata: BTreeMap::from([("id".into(), json!("resp_old"))]),
        provider_metadata: BTreeMap::from([(SOURCE_KEY.into(), json!(WIRE_SOURCE))]),
        native_replay: Some(artifact(
            binding,
            json!([
                msg("msg_before", "before tool"),
                {"type":"reasoning","id":"rs_old","summary":[{"type":"summary_text","text":"hidden plan"}],"encrypted_content":private},
                {"type":"function_call","id":"fc_old","call_id":"call_read","name":"read","arguments":"{ \"path\": \"README.md\" }"},
                msg("msg_after", "after tool"),
                {"type":"compaction","id":"cmp_old","encrypted_content":"old compaction"},
            ]),
        )),
    };
    let final_turn = PersistedModelTurn {
        content: vec![text("final answer")],
        finish_reason: ModelFinishReason::Stop,
        native_replay: Some(artifact(binding, json!([msg("msg_final", "final answer")]))),
        ..turn.clone()
    };
    vec![
        run_started_event(1, run, binding),
        model_turn(run, binding, 2, turn),
        event(
            3,
            run,
            EventPayload::ToolCallStarted {
                start: ToolCallStart {
                    tool_call_id,
                    output: Default::default(),
                    owner: owner.clone(),
                    presentation: crate::test_support::base_presentation(
                        PreparedPresentation::new(
                            SafeDisplayText::new("Read README").unwrap(),
                            None,
                        ),
                    ),
                    operation_fingerprint: OperationFingerprint::from_prepared_operation(
                        &operation(),
                    ),
                    background: false,
                },
            },
        ),
        event(
            4,
            run,
            EventPayload::ToolCallTerminated {
                termination: ToolCallTermination {
                    tool_call_id,
                    owner,
                    outcome: ToolTerminationOutcome::Completed,
                    result: Some(PersistedToolResult {
                        display: vec![],
                        background: None,
                        retained_output: None,
                        title: SafeDisplayText::new("Read README").unwrap(),
                        output: "file contents".into(),
                        metadata: json!({"read": true}),
                        attachments: vec![],
                        additional_messages: vec![],
                        loaded_tools: vec![],
                    }),
                    error: None,
                    presentation: None,
                },
            },
        ),
        model_turn(run, binding, 5, final_turn),
        finish_run(6, run),
    ]
}

#[test]
fn responses_switch_is_request_only_and_keeps_real_call_result() {
    let source = with_wire_model(binding(), WIRE_SOURCE);
    // A wire change under the same public selection still switches models.
    let target = with_wire_model(source.clone(), WIRE_TARGET);
    let events = completed_call_log(&source);
    let directory = tempfile::tempdir().unwrap();
    let store = ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
    let switched = assemble_model_context_with(&events, &store, &target, "system", true).unwrap();
    let [
        _,
        HistoryTurn::Assistant(turn),
        HistoryTurn::Tool(tool),
        HistoryTurn::Assistant(final_turn),
    ] = switched.history.as_slice()
    else {
        panic!("lost the assistant/call/result sequence")
    };
    let [
        AssistantPart::Text(before),
        AssistantPart::ToolCall(call),
        AssistantPart::Text(after),
    ] = turn.message.content.as_slice()
    else {
        panic!("projected unexpectedly: {:?}", turn.message.content)
    };
    assert_eq!(before.text, "before tool");
    assert_eq!(after.text, "after tool");
    assert_eq!(call.name, "read");
    assert_eq!(call.id, "call_read");
    assert_eq!(
        call.raw_input.as_deref(),
        Some(r#"{ "path": "README.md" }"#)
    );
    assert!(call.provider_item_id.is_none());
    let [result] = tool.results.as_slice() else {
        panic!("expected one recorded result")
    };
    assert_eq!(result.tool_call_id, call.id);
    assert_eq!(
        result.content,
        ToolContent::Mixed(vec![
            ContentValue::Text("file contents".into()),
            ContentValue::Json(json!({"metadata": {"read": true}, "title":"Read README"})),
        ])
    );
    assert_eq!(
        final_turn.message.content,
        vec![AssistantPart::Text(TextPart::new("final answer"))]
    );
    for turn in [turn, final_turn] {
        assert!(turn.finish.native_replay.is_none());
        assert!(turn.finish.response_metadata.is_empty());
        assert!(turn.finish.provider_metadata.is_empty());
    }
    assert_eq!(switched.replay_decisions.len(), 2);
    for (decision, index) in switched.replay_decisions.iter().zip([1, 3]) {
        assert_eq!(decision.history_index, index);
        assert!(matches!(
            decision.disposition,
            ReplayDisposition::DiscardedForeignModelSelection { .. }
        ));
    }
    let native = assemble_model_context_with(&events, &store, &source, "system", true).unwrap();
    let HistoryTurn::Assistant(original) = &native.history[1] else {
        panic!("missing original turn")
    };
    assert!(original.finish.native_replay.is_some());
    assert!(
        matches!(&original.message.content[3], AssistantPart::ToolCall(call) if call.provider_item_id.as_deref() == Some("fc_old"))
    );
    assert!(native.replay_decisions.is_empty());
    assert_eq!(
        assemble_model_context(&events, &store, &target, "system").unwrap(),
        native,
    );
    assert_eq!(
        assemble_full_history(&events, &store, &target, "system").unwrap(),
        native.history
    );
}

#[test]
fn responses_same_wire_across_responses_adapters_stays_native_even_in_flight() {
    let source = with_wire_model(binding(), WIRE_SOURCE);
    let mut compatible = with_wire_model(model_binding_named("fallback-one"), WIRE_SOURCE);
    compatible.descriptor.adapter_id = AdapterId::new("oven.azure.openai.responses");
    let mut events = completed_call_log(&source);
    events.truncate(4);
    let directory = tempfile::tempdir().unwrap();
    let store = ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
    let context =
        assemble_model_context_with(&events, &store, &compatible, "system", true).unwrap();
    let HistoryTurn::Assistant(turn) = &context.history[1] else {
        panic!("missing retained turn")
    };
    assert!(turn.finish.native_replay.is_some());
    assert!(context.replay_decisions.is_empty());
}

#[test]
fn responses_switch_fails_before_pruning_unfaithful_history() {
    let source = with_wire_model(binding(), WIRE_SOURCE);
    let target = with_wire_model(model_binding_named("fallback-one"), WIRE_TARGET);
    let directory = tempfile::tempdir().unwrap();
    let store = ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
    let events = completed_call_log(&source);
    let assert_unsafe = |events: &[StoredEvent]| {
        assert!(matches!(
            assemble_model_context_with(events, &store, &target, "system", true),
            Err(HistoryError::UnsafeResponsesModelSwitch { turn_seq: 2, .. })
        ))
    };

    // Even a completed tool does not authorize rewriting a current-run continuation.
    assert_unsafe(&events[..4]);

    // Both missing and synthetic tool replies fail before ordinary replay can prune the call.
    let mut missing = events.clone();
    missing.remove(3);
    assert_unsafe(&missing);
    let mut fake = events.clone();
    let EventPayload::ToolCallTerminated { termination } = &mut fake[3].payload else {
        unreachable!()
    };
    termination.outcome = ToolTerminationOutcome::Cancelled;
    assert_unsafe(&fake);

    let mut wrong_owner = events.clone();
    let EventPayload::ToolCallTerminated { termination } = &mut wrong_owner[3].payload else {
        unreachable!()
    };
    termination.owner.content_index = 0;
    assert_unsafe(&wrong_owner);

    let mut legacy = events.clone();
    let EventPayload::ModelTurnCommitted { turn, .. } = &mut legacy[1].payload else {
        unreachable!()
    };
    turn.provider_metadata.remove(SOURCE_KEY);
    assert_unsafe(&legacy);

    let mut bad_content = events;
    let EventPayload::ModelTurnCommitted { turn, .. } = &mut bad_content[1].payload else {
        unreachable!()
    };
    turn.content.push(PersistedAssistantPart::Custom {
        kind: SafeCode::new("openai.responses.unknown").unwrap(),
        data: json!("visible semantics"),
        metadata: None,
    });
    assert_unsafe(&bad_content);
}

#[test]
fn responses_switch_recognizes_a_historical_turn_without_a_retained_run_finish() {
    let source = with_wire_model(binding(), WIRE_SOURCE);
    let target = with_wire_model(model_binding_named("fallback-one"), WIRE_TARGET);
    let mut events = completed_call_log(&source);
    let run = RunId::new_v7();
    events.push(run_started_event(7, run, &target));
    let directory = tempfile::tempdir().unwrap();
    let store = ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
    let whole = assemble_model_context_with(&events, &store, &target, "system", true).unwrap();
    // A checkpoint can keep a call by back-reference without keeping the old
    // run finish. The later admission still proves that call is historical.
    events.remove(5);
    assert_eq!(
        assemble_model_context_with(&events, &store, &target, "system", true).unwrap(),
        whole,
    );
}

#[test]
fn responses_switch_does_not_replace_in_flight_plain_replay() {
    let source = with_wire_model(binding(), WIRE_SOURCE);
    let target = with_wire_model(model_binding_named("fallback-one"), WIRE_TARGET);
    let mut events = completed_call_log(&source);
    events.pop();
    events.drain(1..4);
    let directory = tempfile::tempdir().unwrap();
    let store = ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
    let context = assemble_model_context_with(&events, &store, &target, "system", true).unwrap();
    let HistoryTurn::Assistant(turn) = &context.history[1] else {
        panic!("missing text turn")
    };
    assert!(turn.finish.native_replay.is_some());
    assert!(context.replay_decisions.is_empty());
}
