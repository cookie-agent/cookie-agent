use std::collections::{BTreeMap, HashSet};

use cookie_agent_protocol::{
    AgentMdEntry, AssistantToolCallRef, BoundedDisplayText, ContextCheckpoint,
    ContextCheckpointBoundaries, ContextCheckpointBudgets, ContextCheckpointCommit,
    DelegatedContextRole, DelegatedContextTurn, EventPayload, FrozenModelBinding,
    InternalAgentInvocationId, InternalAgentRunId, InternalSummaryCheckpoint, ModelCallId,
    ModelFinishReason, ModelKey, ModelSelection, NativeContextScope, NativeReplayArtifact,
    OperationFingerprint, PermissionAction, PersistedAssistantPart, PersistedModelTurn,
    PersistedToolResult, PreparedApprovalResource, PreparedBindingLifetime,
    PreparedCapabilityOperation, PreparedOperationIdentity, PreparedPresentation,
    PreparedResourceDigest, PreparedResourceIdentity, ProducerDeliveryMode, ProducerIdempotencyKey,
    ProducerMessageId, ProducerOwner, ProviderId, ReplayDisposition, ResolvedModelRef, RunId,
    SafeCode, SafeDisplayText, SessionId, SessionStatus, Sha256Digest, StoredEvent,
    SummaryByteLimit, ToolCallId, ToolCallStart, ToolCallTermination, ToolEmittedContent,
    ToolEmittedMessage, ToolEmittedMessageRole, ToolTerminationOutcome, Usage,
};
use oven_sdk::{
    AdapterId, HistoryTurn, NativeContextScope as OvenNativeContextScope,
    NativeContextWindow as OvenNativeContextWindow, ReplayDecision as OvenReplayDecision,
    ReplayDisposition as OvenReplayDisposition, ResourceId, SystemMessage, SystemPart, TextPart,
};

use crate::goal_projection::GoalProducerProjection;

use super::{
    INTERRUPTED_TURN_MARKER, SummaryFrame, TOOL_EMITTED_SYSTEM_USER_MARKER, adapter_replay_warning,
    assemble_full_history, assemble_model_context, checkpoint_retained_history,
    compaction_prefix_history, compaction_tail_candidates, framed_compaction_summary,
    persist_usage, project_summary_context, replay_warnings, restore_replay,
    tool_output_elision_marker, tool_result_part, wire_model,
};

#[test]
fn zero_reasoning_tokens_with_streamed_reasoning_are_recorded_as_unknown() {
    let usage = oven_sdk::Usage {
        output_tokens: Some(40),
        output_tokens_text: Some(40),
        output_tokens_reasoning: Some(0),
        ..oven_sdk::Usage::default()
    };
    let reasoning = oven_sdk::AssistantPart::Reasoning(oven_sdk::ReasoningPart::new("thinking"));
    let text = oven_sdk::AssistantPart::Text(TextPart::new("answer"));

    let streamed = persist_usage(usage.clone(), &[reasoning, text.clone()]);
    assert_eq!(streamed.output_tokens, Some(40));
    assert_eq!(streamed.output_tokens_reasoning, None);
    assert_eq!(streamed.output_tokens_text, None);

    let silent = persist_usage(
        usage.clone(),
        &[
            oven_sdk::AssistantPart::Reasoning(oven_sdk::ReasoningPart::new("")),
            text.clone(),
        ],
    );
    assert_eq!(silent.output_tokens_reasoning, Some(0));
    assert_eq!(silent.output_tokens_text, Some(40));

    let reported = persist_usage(
        oven_sdk::Usage {
            output_tokens_text: Some(30),
            output_tokens_reasoning: Some(10),
            ..usage
        },
        &[
            oven_sdk::AssistantPart::Reasoning(oven_sdk::ReasoningPart::new("thinking")),
            text,
        ],
    );
    assert_eq!(reported.output_tokens_reasoning, Some(10));
    assert_eq!(reported.output_tokens_text, Some(30));
}

#[test]
fn replay_source_wire_id_round_trips_without_becoming_a_local_selection_key() {
    let mut binding = binding();
    let wire = "vendor/model[wire]:v1";
    binding
        .descriptor
        .provider_metadata
        .insert("cookie_agent.wire_model_id".into(), serde_json::json!(wire));
    let artifact = oven_sdk::NativeReplayArtifact::capture(
        binding.descriptor.adapter_id.clone(),
        OvenNativeContextScope::new(
            binding.descriptor.identity.provider_id.clone(),
            oven_sdk::ModelId::new(wire),
            ResourceId::new("resource").unwrap(),
        )
        .unwrap(),
        serde_json::json!({"opaque":true}),
    )
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let store = crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
    let mut finish = oven_sdk::Finish::new(Default::default(), oven_sdk::FinishReason::Stop);
    finish.native_replay = Some(artifact);
    let turn = oven_sdk::CompletedTurn::new(
        oven_sdk::AssistantMessage::new(vec![oven_sdk::AssistantPart::Text(
            oven_sdk::TextPart::new("text"),
        )]),
        finish,
    );
    let (mut persisted, _) =
        super::persist_turn(turn, &store, crate::test_session_id(), &binding).unwrap();
    assert_eq!(
        persisted.native_replay.as_ref().unwrap().scope().model_id,
        binding.selection.model.model_id()
    );
    let (restored, _) = super::restore_turn_with_store(
        &persisted,
        &wire_model(&binding),
        store.for_session(Some(crate::test_session_id())),
        &binding,
    )
    .unwrap();
    assert_eq!(
        restored
            .finish
            .native_replay
            .unwrap()
            .source_wire_model_id()
            .unwrap()
            .as_str(),
        wire
    );
    persisted
        .provider_metadata
        .remove("cookie_agent.replay_source_wire_model_id");
    let (legacy, _) = super::restore_turn_with_store(
        &persisted,
        &wire_model(&binding),
        store.for_session(Some(crate::test_session_id())),
        &binding,
    )
    .unwrap();
    assert!(
        legacy
            .finish
            .native_replay
            .unwrap()
            .source_wire_model_id()
            .is_none()
    );
}

#[test]
fn required_vertex_call_witness_survives_persistence_without_native_artifact() {
    let binding = binding();
    let mut call = oven_sdk::ToolCallPart::new("call", "inspect", serde_json::json!({}));
    oven_sdk::replay::mark_required_vertex_signature(
        &mut call,
        &serde_json::json!({"functionCall":{"name":"inspect","args":{}},"thoughtSignature":"opaque-required-state"}),
    );
    let turn = oven_sdk::CompletedTurn::new(
        oven_sdk::AssistantMessage::new(vec![oven_sdk::AssistantPart::ToolCall(call)]),
        oven_sdk::Finish::new(Default::default(), oven_sdk::FinishReason::ToolCalls),
    );
    let directory = tempfile::tempdir().unwrap();
    let store = crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
    let (persisted, _) =
        super::persist_turn(turn, &store, crate::test_session_id(), &binding).unwrap();
    let encoded = serde_json::to_string(&persisted).unwrap();
    assert!(!encoded.contains("opaque-required-state"));
    let persisted = serde_json::from_str(&encoded).unwrap();
    let (restored, _) = super::restore_turn_with_store(
        &persisted,
        &wire_model(&binding),
        store.for_session(Some(crate::test_session_id())),
        &binding,
    )
    .unwrap();
    assert!(restored.finish.native_replay.is_none());
    assert!(oven_sdk::replay::has_required_vertex_signature(
        &restored.message.content
    ));
}

#[test]
fn invalid_model_identifiers_are_normalized_and_warned() {
    let binding = binding();
    let directory = tempfile::tempdir().unwrap();
    let store = crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
    let turn = oven_sdk::CompletedTurn::new(
        oven_sdk::AssistantMessage::new(vec![
            oven_sdk::AssistantPart::ToolCall(oven_sdk::ToolCallPart::new(
                "call-empty",
                "",
                serde_json::json!({}),
            )),
            oven_sdk::AssistantPart::ToolCall(oven_sdk::ToolCallPart::new(
                "call-invalid",
                "Bad Name",
                serde_json::json!({}),
            )),
            oven_sdk::AssistantPart::ToolCall(oven_sdk::ToolCallPart::new(
                "call-prefixed",
                " Bad Name",
                serde_json::json!({}),
            )),
            oven_sdk::AssistantPart::ToolCall(oven_sdk::ToolCallPart::new(
                "call-valid",
                "inspect",
                serde_json::json!({}),
            )),
            oven_sdk::AssistantPart::Custom(oven_sdk::CustomPart::new(
                "Bad Kind",
                serde_json::json!({}),
            )),
        ]),
        oven_sdk::Finish::new(Default::default(), oven_sdk::FinishReason::ToolCalls),
    );

    let (persisted, warnings) =
        super::persist_turn(turn, &store, crate::test_session_id(), &binding).unwrap();

    let identifiers = persisted
        .content
        .iter()
        .map(|part| match part {
            PersistedAssistantPart::ToolCall { name, .. } => name.as_str().to_owned(),
            PersistedAssistantPart::Custom { kind, .. } => kind.as_str().to_owned(),
            other => panic!("unexpected persisted part: {other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        identifiers,
        vec![
            "unnamed-tool",
            "bad_name",
            "x_bad_name",
            "inspect",
            "bad_kind"
        ]
    );
    assert_eq!(warnings.len(), 4);
    assert!(
        warnings
            .iter()
            .all(|warning| warning.as_str().contains("was normalized to"))
    );
    assert!(
        warnings
            .iter()
            .any(|warning| warning.as_str().contains("\"Bad Name\""))
    );
}

#[test]
fn normalize_safe_code_truncates_long_and_multibyte_identifiers() {
    let binding = binding();
    let directory = tempfile::tempdir().unwrap();
    let store = crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
    let long = "a".repeat(SafeCode::MAX_BYTES + 1);
    let multibyte = "工具Name";
    let turn = oven_sdk::CompletedTurn::new(
        oven_sdk::AssistantMessage::new(vec![
            oven_sdk::AssistantPart::ToolCall(oven_sdk::ToolCallPart::new(
                "call-long",
                long.clone(),
                serde_json::json!({}),
            )),
            oven_sdk::AssistantPart::ToolCall(oven_sdk::ToolCallPart::new(
                "call-multibyte",
                multibyte,
                serde_json::json!({}),
            )),
        ]),
        oven_sdk::Finish::new(Default::default(), oven_sdk::FinishReason::ToolCalls),
    );

    let (persisted, warnings) =
        super::persist_turn(turn, &store, crate::test_session_id(), &binding).unwrap();

    let names = persisted
        .content
        .iter()
        .map(|part| match part {
            PersistedAssistantPart::ToolCall { name, .. } => name.as_str().to_owned(),
            other => panic!("unexpected persisted part: {other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(names[0].len(), SafeCode::MAX_BYTES);
    assert!(names[0].bytes().all(|byte| byte == b'a'));
    assert_eq!(names[1], "x______name");
    assert!(
        warnings[0].as_str().contains(&format!("\"{long}\"")),
        "the original provider name must stay quoted in the warning"
    );
    assert!(
        warnings[1].as_str().contains(&format!("\"{multibyte}\"")),
        "multibyte provider names must stay quoted in the warning"
    );
}

#[test]
fn excessive_normalization_warnings_are_deduplicated_and_capped() {
    let binding = binding();
    let directory = tempfile::tempdir().unwrap();
    let store = crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
    let content = (0..300)
        .map(|index| {
            oven_sdk::AssistantPart::ToolCall(oven_sdk::ToolCallPart::new(
                format!("call-{index}"),
                format!("Bad Name {index}"),
                serde_json::json!({}),
            ))
        })
        .collect();
    let turn = oven_sdk::CompletedTurn::new(
        oven_sdk::AssistantMessage::new(content),
        oven_sdk::Finish::new(Default::default(), oven_sdk::FinishReason::ToolCalls),
    );

    let (_, warnings) =
        super::persist_turn(turn, &store, crate::test_session_id(), &binding).unwrap();

    assert_eq!(warnings.len(), 256);
    assert_eq!(
        warnings.last().unwrap().as_str(),
        "additional warnings truncated (45 omitted)"
    );
}

#[test]
fn duplicate_normalization_warnings_collapse_before_capping() {
    let binding = binding();
    let directory = tempfile::tempdir().unwrap();
    let store = crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
    let content = (0..300)
        .map(|index| {
            oven_sdk::AssistantPart::ToolCall(oven_sdk::ToolCallPart::new(
                format!("call-{index}"),
                "",
                serde_json::json!({}),
            ))
        })
        .collect();
    let turn = oven_sdk::CompletedTurn::new(
        oven_sdk::AssistantMessage::new(content),
        oven_sdk::Finish::new(Default::default(), oven_sdk::FinishReason::ToolCalls),
    );

    let (_, warnings) =
        super::persist_turn(turn, &store, crate::test_session_id(), &binding).unwrap();

    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].as_str().contains("unnamed-tool"));
}

#[test]
fn tool_result_materializes_output_and_metadata_as_separate_values() {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
    let session_id = SessionId::new_v7();
    let result = PersistedToolResult {
        display: Vec::new(),
        background: None,
        retained_output: None,
        title: SafeDisplayText::new("Subagent steered").unwrap(),
        output: format!("Subagent steered. [subagent session {session_id}; running]"),
        metadata: serde_json::json!({"session_id": session_id, "status": "running"}),
        attachments: Vec::new(),
        additional_messages: Vec::new(),
        loaded_tools: Vec::new(),
    };
    let part =
        tool_result_part(&result, store.for_session(Some(crate::test_session_id()))).unwrap();
    let oven_sdk::ToolContent::Mixed(values) = part.content else {
        panic!("expected mixed tool content");
    };
    assert_eq!(values.len(), 2);
    assert!(matches!(&values[0], oven_sdk::ContentValue::Text(text) if text == &result.output));
    assert!(
        matches!(&values[1], oven_sdk::ContentValue::Json(value) if value == &serde_json::json!({
            "title": result.title,
            "metadata": result.metadata,
        }))
    );
}

#[test]
fn a_missing_or_damaged_attachment_becomes_a_note_instead_of_an_error() {
    let directory = tempfile::tempdir().unwrap();
    let artifacts = directory.path().join("artifacts");
    let store = crate::ArtifactRouter::open_flat(artifacts.clone()).unwrap();
    let session = crate::test_session_id();
    let attachment = |content: &[u8]| {
        let (reference, digest) = store.retain(session, content).unwrap();
        cookie_agent_protocol::ToolAttachment {
            mime_type: cookie_agent_protocol::MimeType::new("image/png").unwrap(),
            filename: Some("shot.png".into()),
            byte_length: content.len() as u64,
            sha256: cookie_agent_protocol::Sha256Digest::new(digest).unwrap(),
            reference,
        }
    };
    let (kept, lost, damaged) = (
        attachment(b"kept image"),
        attachment(b"lost image"),
        attachment(b"damaged image"),
    );
    std::fs::remove_file(artifacts.join(lost.sha256.as_str())).unwrap();
    std::fs::write(artifacts.join(damaged.sha256.as_str()), b"other  bytes!").unwrap();
    let result = PersistedToolResult {
        display: Vec::new(),
        background: None,
        retained_output: None,
        title: SafeDisplayText::new("Screenshot").unwrap(),
        output: "captured".into(),
        metadata: serde_json::Value::Null,
        attachments: vec![kept, lost, damaged],
        additional_messages: Vec::new(),
        loaded_tools: Vec::new(),
    };
    let part = tool_result_part(&result, store.for_session(Some(session))).unwrap();
    let oven_sdk::ToolContent::Mixed(values) = part.content else {
        panic!("expected mixed tool content");
    };
    assert!(matches!(&values[2], oven_sdk::ContentValue::File(_)));
    for value in &values[3..] {
        assert!(
            matches!(value, oven_sdk::ContentValue::Text(text)
                if text == "[shot.png (image/png) is unavailable: its stored copy is missing or damaged]"),
            "{value:?}"
        );
    }
}

#[test]
fn a_stored_user_file_part_becomes_a_file_input_part() {
    use cookie_agent_protocol::{ArtifactRef, Open, UserContent, UserContentPart};
    let directory = tempfile::tempdir().unwrap();
    let artifacts = directory.path().join("artifacts");
    let store = crate::ArtifactRouter::open_flat(artifacts.clone()).unwrap();
    let session = SessionId(uuid::Uuid::from_u128(1));
    let file = |content: &[u8], filename: &str| {
        let (_, sha256) = store.retain(session, content).unwrap();
        Open::Known(UserContentPart::File {
            artifact: ArtifactRef {
                sha256,
                byte_length: content.len() as u64,
                media_type: "image/png".into(),
                filename: Some(filename.into()),
                folder: None,
            },
        })
    };
    let kept = file(b"user image", "screenshot.png");
    let lost = file(b"lost image", "lost.png");
    let Open::Known(UserContentPart::File { artifact }) = &lost else {
        unreachable!()
    };
    std::fs::remove_file(artifacts.join(&artifact.sha256)).unwrap();
    let run = RunId::new_v7();
    let content = UserContent::new(vec![
        Open::Known(UserContentPart::Text {
            text: "What is wrong with this layout?".into(),
        }),
        kept,
        lost,
    ])
    .unwrap();
    let events = vec![
        event(
            1,
            run,
            EventPayload::UserInputSubmitted {
                content,
                client_input_id: None,
            },
        ),
        event(2, run, EventPayload::UserInputApplied { user_input_seq: 1 }),
    ];
    let history = assemble_full_history(&events, &store, &binding(), "system").unwrap();
    let Some(oven_sdk::HistoryTurn::User(message)) = history.last() else {
        panic!("expected a user turn: {history:?}");
    };
    assert!(matches!(
        &message.content[0],
        oven_sdk::InputPart::Text(text) if text.text == "What is wrong with this layout?"
    ));
    // Each file has its label just before it, which names its artifact.
    let label = |index: usize| match &message.content[index] {
        oven_sdk::InputPart::Text(text) => text.text.clone(),
        other => panic!("expected a label: {other:?}"),
    };
    assert!(
        label(1).starts_with(
            "[file screenshot.png attached to this user message · image/png · 10 B · artifact "
        ) && label(1).ends_with(']'),
        "{}",
        label(1)
    );
    assert!(matches!(
        &message.content[2],
        oven_sdk::InputPart::File(file)
            if file.media_type == "image/png"
                && file.filename.as_deref() == Some("screenshot.png")
                && matches!(&file.source, oven_sdk::FileSource::Bytes(bytes) if bytes.as_ref() == b"user image")
    ));
    assert!(
        label(3).starts_with(
            "[file lost.png attached to this user message · image/png · 10 B · artifact "
        ),
        "{}",
        label(3)
    );
    assert!(matches!(
        &message.content[4],
        oven_sdk::InputPart::Text(text)
            if text.text == "[lost.png (image/png) is unavailable: its stored copy is missing or damaged]"
    ));
}

#[test]
fn compaction_summary_framing_is_byte_stable() {
    use cookie_agent_protocol::model_text::{COMPACTION_SUMMARY_PREFIX, COMPACTION_SUMMARY_SUFFIX};
    assert_eq!(
        COMPACTION_SUMMARY_PREFIX,
        "This session is being continued from a previous conversation that ran out of context. The summary below covers the earlier portion of the conversation.\n\n<summary>\n"
    );
    assert_eq!(
        COMPACTION_SUMMARY_SUFFIX,
        "\n</summary>\n\nPlease continue the conversation from where we left off without asking the user any further questions."
    );
    assert_eq!(
        framed_compaction_summary("state"),
        format!("{COMPACTION_SUMMARY_PREFIX}state{COMPACTION_SUMMARY_SUFFIX}")
    );
}

#[test]
/// A coming checkpoint composes the context afresh: it keeps the `AGENTS.md`
/// turn and carries no loaded skill (forever sessions spec, section 5.2).
fn checkpoint_accounting_retains_agent_md_and_no_skill_body() {
    let run = RunId::new_v7();
    let skill_event = |seq, name: &str, body: &str| {
        event(
            seq,
            run,
            EventPayload::SkillLoaded {
                name: name.into(),
                rendered_body: body.into(),
                source_path: format!("/{name}/SKILL.md"),
                args: String::new(),
                base_dir: format!("/{name}"),
                supporting_files: Vec::new(),
            },
        )
    };
    let events = vec![
        event(
            1,
            run,
            EventPayload::AgentMdLoaded {
                project: None,
                attachment: cookie_agent_protocol::AttachmentName::new("local").unwrap(),
                entries: vec![AgentMdEntry {
                    source: SafeDisplayText::new("/workspace/AGENTS.md").unwrap(),
                    content: "pinned AGENTS.md context".into(),
                    byte_length: 22,
                }],
                user: false,
                workspace: None,
                in_place: false,
            },
        ),
        skill_event(2, "one", "first pinned body"),
        skill_event(3, "two", "second pinned body"),
    ];
    let history = vec![
        HistoryTurn::system(SystemMessage::new(vec![SystemPart::Text(TextPart::new(
            "system",
        ))])),
        HistoryTurn::user(super::user_text("pinned AGENTS.md context")),
        HistoryTurn::user(super::user_text(&framed_compaction_summary(
            "stale summary",
        ))),
        HistoryTurn::user(super::user_text("first pinned body")),
        HistoryTurn::user(super::user_text("second pinned body")),
        HistoryTurn::user(super::user_text("discarded conversation")),
    ];
    let native = checkpoint_retained_history(&history, &events, None, None);
    assert_eq!(native.len(), 2);
    let summarized = checkpoint_retained_history(&history, &events, None, Some("summary"));
    assert_eq!(summarized.len(), 3);
    let encoded = serde_json::to_string(&summarized).expect("history JSON");
    assert!(!encoded.contains("first pinned body"));
    assert!(!encoded.contains("second pinned body"));
    assert!(encoded.contains("pinned AGENTS.md context"));
    assert!(encoded.contains("<summary>\\nsummary"));
    assert!(!encoded.contains("stale summary"));
    assert!(!encoded.contains("discarded conversation"));
}

#[test]
fn agent_md_turn_uses_system_reminder_with_contents_blocks() {
    let rendered = super::agent_md_turn(&[super::AgentMdSource {
        attachment: "local",
        project: false,
        user: false,
        workspace: None,
        entries: &[AgentMdEntry {
            source: SafeDisplayText::new("/workspace/AGENTS.md").unwrap(),
            content: "project rules".into(),
            byte_length: 13,
        }],
    }]);
    assert_eq!(
        rendered,
        "<system-reminder>\nAs you answer the user's questions, you can use the following context:\n# AGENTS.md\nCodebase and user instructions are shown below. Be sure to adhere to these instructions.\nIMPORTANT: These instructions OVERRIDE any default behavior and you MUST follow them exactly as written.\n\n<contents from=\"/workspace/AGENTS.md\">\nproject rules\n</contents>\n\nIMPORTANT: this context may or may not be relevant to your tasks. You should not respond to this context unless it is highly relevant to your task.\n</system-reminder>"
    );
}

#[test]
fn replay_orders_agent_md_then_the_conversation_with_skills_in_place() {
    let run = RunId::new_v7();
    let mut delegated = event(
        1,
        run,
        EventPayload::DelegatedContextSeeded {
            invocation_id: cookie_agent_protocol::InvocationId::new_v7(),
            turns: vec![DelegatedContextTurn {
                role: DelegatedContextRole::User,
                text: "delegated seed".into(),
            }],
        },
    );
    delegated.run_id = None;
    let events = vec![
        delegated,
        event(
            2,
            run,
            EventPayload::SkillLoaded {
                name: "ordered-skill".into(),
                rendered_body: "loaded skill body".into(),
                source_path: "/skills/ordered-skill/SKILL.md".into(),
                args: String::new(),
                base_dir: "/skills/ordered-skill".into(),
                supporting_files: Vec::new(),
            },
        ),
        event(
            3,
            run,
            EventPayload::AgentMdLoaded {
                project: None,
                attachment: cookie_agent_protocol::AttachmentName::new("local").unwrap(),
                entries: vec![AgentMdEntry {
                    source: SafeDisplayText::new("/workspace/AGENTS.md").unwrap(),
                    content: "AGENTS.md context body".into(),
                    byte_length: 20,
                }],
                user: false,
                workspace: None,
                in_place: false,
            },
        ),
    ];
    let directory = tempfile::tempdir().unwrap();
    let store = crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
    let history = assemble_full_history(&events, &store, &binding(), "system prompt").unwrap();
    assert_eq!(history.len(), 4);
    let rendered = history
        .iter()
        .map(|turn| serde_json::to_string(turn).unwrap())
        .collect::<Vec<_>>();
    assert!(rendered[0].contains("system prompt"));
    assert!(rendered[1].contains("AGENTS.md context body"));
    // With no checkpoint or refresh yet, the skill sits where it was loaded
    // (frozen context spec, section 6.4).
    assert!(rendered[2].contains("delegated seed"));
    assert!(rendered[3].contains("loaded skill body"));
}

#[test]
fn tool_elision_marker_is_stable_and_contains_the_bare_artifact_id() {
    let artifact_id = "a".repeat(64);
    assert_eq!(
        tool_output_elision_marker(&artifact_id, 12_345, 0),
        "[tool output elided; 12345 bytes retained; read it with `read_artifact(artifact=\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\")`]"
    );
    assert_eq!(
        tool_output_elision_marker(&artifact_id, 12_345, 2),
        "[tool output elided; 12345 bytes retained; read it with `read_artifact(artifact=\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\")`] 2 tool-emitted message(s) were elided with this result and are not recoverable."
    );
}
use crate::test_support::{model_binding as binding, model_binding_named, variant_model_binding};

fn event(seq: u64, run: RunId, payload: EventPayload) -> StoredEvent {
    StoredEvent {
        engine_version: None,
        origin: None,
        session_id: SessionId(uuid::Uuid::from_u128(1)),
        run_id: Some(run),
        seq,
        timestamp: jiff::Timestamp::new(seq as i64, 0).expect("timestamp"),
        payload,
    }
}

fn producer_accepted_event(
    seq: u64,
    message_id: ProducerMessageId,
    owner: ProducerOwner,
    key: &str,
    body: &str,
) -> StoredEvent {
    let mut event = event(
        seq,
        RunId::new_v7(),
        EventPayload::ProducerMessageAccepted {
            message_id,
            producer_owner: owner,
            mode: ProducerDeliveryMode::Steer,
            idempotency_key: ProducerIdempotencyKey::new(key).unwrap(),
            description: cookie_agent_protocol::SafeDisplayText::new("Producer result").unwrap(),
            body: body.into(),
            reminder: None,
            agent_hop: None,
            retained_output: None,
        },
    );
    event.run_id = None;
    event
}

fn run_started_event(seq: u64, run: RunId, binding: &FrozenModelBinding) -> StoredEvent {
    let agent =
        crate::test_support::agent_snapshot("test", cookie_agent_protocol::AgentMode::Primary);
    let revision = format!("sha256:{}", "0".repeat(64));
    event(
        seq,
        run,
        EventPayload::RunStarted {
            client_run_id: cookie_agent_protocol::ClientRunId::new(format!("run-{seq}")).unwrap(),
            selection: crate::test_support::run_selection("test"),
            revisions: Some(cookie_agent_protocol::RuntimeRevisions {
                runtime_revision: cookie_agent_protocol::RuntimeRevision::new(revision.clone())
                    .unwrap(),
                catalog_revision: cookie_agent_protocol::CatalogRevision::new(revision.clone())
                    .unwrap(),
                provider_state_revision: cookie_agent_protocol::ProviderStateRevision::new(
                    revision.clone(),
                )
                .unwrap(),
                model_revision: cookie_agent_protocol::ModelRevision::new(revision.clone())
                    .unwrap(),
                agent_revision: cookie_agent_protocol::AgentRevision::new(revision.clone())
                    .unwrap(),
                recipe_registry_revision: cookie_agent_protocol::RecipeRegistryRevision::new(
                    revision,
                )
                .unwrap(),
                manifest_revision: binding.manifest_revision.clone(),
            }),
            internal_agents: crate::test_support::internal_agent_definitions(),
            agent: Some(Box::new(agent)),
            input_through_seq: seq,
        },
    )
}

#[test]
fn producer_body_materializes_only_at_the_effective_admission() {
    let message_id = ProducerMessageId::new_v7();
    let first_run = RunId::new_v7();
    let retry_run = RunId::new_v7();
    let accepted = producer_accepted_event(
        1,
        message_id,
        ProducerOwner::external(
            cookie_agent_protocol::ProducerSource::plugin("jobs").unwrap(),
            cookie_agent_protocol::ProducerName::default_name(),
        ),
        "job:7",
        "durable producer result",
    );
    let directory = tempfile::tempdir().unwrap();
    let store = crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
    let current_binding = binding();

    let accepted_history = assemble_full_history(
        std::slice::from_ref(&accepted),
        &store,
        &current_binding,
        "system",
    )
    .unwrap();
    assert_eq!(accepted_history.len(), 1);

    let events = vec![
        accepted,
        event(
            2,
            first_run,
            EventPayload::ProducerMessageAdmitted { message_id },
        ),
        event(
            3,
            first_run,
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::Interrupted {
                reason: None,
            }),
        ),
        event(
            4,
            retry_run,
            EventPayload::ProducerMessageAdmitted { message_id },
        ),
    ];
    let history = assemble_full_history(&events, &store, &current_binding, "system").unwrap();
    assert_eq!(history.len(), 2);
    let rendered = serde_json::to_string(&history).unwrap();
    assert_eq!(rendered.matches("durable producer result").count(), 1);
}

#[test]
fn pending_producer_body_requires_admission_to_the_current_run() {
    let message_id = ProducerMessageId::new_v7();
    let run_a = RunId::new_v7();
    let run_b = RunId::new_v7();
    let current_binding = binding();
    let mut events = vec![
        producer_accepted_event(
            1,
            message_id,
            ProducerOwner::external(
                cookie_agent_protocol::ProducerSource::plugin("jobs").unwrap(),
                cookie_agent_protocol::ProducerName::default_name(),
            ),
            "job:run-boundary",
            "pending producer body",
        ),
        run_started_event(2, run_a, &current_binding),
        event(
            3,
            run_a,
            EventPayload::ProducerMessageAdmitted { message_id },
        ),
        event(
            4,
            run_a,
            EventPayload::run_finished(cookie_agent_protocol::RunOutcome::Cancelled {
                reason: None,
            }),
        ),
        run_started_event(5, run_b, &current_binding),
    ];
    let directory = tempfile::tempdir().unwrap();
    let store = crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();

    let old_admission_history =
        assemble_full_history(&events, &store, &current_binding, "system").unwrap();
    assert!(
        !serde_json::to_string(&old_admission_history)
            .unwrap()
            .contains("pending producer body")
    );

    events.push(event(
        6,
        run_b,
        EventPayload::ProducerMessageAdmitted { message_id },
    ));
    let readmitted_history =
        assemble_full_history(&events, &store, &current_binding, "system").unwrap();
    assert_eq!(
        serde_json::to_string(&readmitted_history)
            .unwrap()
            .matches("pending producer body")
            .count(),
        1
    );
    let projection = crate::goal_projection::GoalProducerProjection::from_events(&events);
    assert_eq!(projection.messages[0].admission, Some((run_b, 6)));
    assert!(!projection.messages[0].consumed);
}

#[test]
fn discarded_producer_body_is_absent_from_history() {
    let message_id = ProducerMessageId::new_v7();
    let run = RunId::new_v7();
    let owner = ProducerOwner::external(
        cookie_agent_protocol::ProducerSource::plugin("jobs").unwrap(),
        cookie_agent_protocol::ProducerName::default_name(),
    );
    let accepted = producer_accepted_event(
        1,
        message_id,
        owner.clone(),
        "job:discarded",
        "discarded producer body",
    );
    let mut discarded = event(
        3,
        run,
        EventPayload::ProducerMessageDiscarded {
            message_id,
            reminder: None,
            producer_owner: owner,
        },
    );
    discarded.run_id = None;
    let events = vec![
        accepted,
        event(2, run, EventPayload::ProducerMessageAdmitted { message_id }),
        discarded,
    ];
    let directory = tempfile::tempdir().unwrap();
    let store = crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();

    let history = assemble_full_history(&events, &store, &binding(), "system").unwrap();
    assert!(
        !serde_json::to_string(&history)
            .unwrap()
            .contains("discarded producer body")
    );
}

#[test]
fn claimed_snapshot_retains_covered_producer_input() {
    let message_id = ProducerMessageId::new_v7();
    let run = RunId::new_v7();
    let current_binding = binding();
    let events = vec![
        producer_accepted_event(
            1,
            message_id,
            ProducerOwner::external(
                cookie_agent_protocol::ProducerSource::plugin("jobs").unwrap(),
                cookie_agent_protocol::ProducerName::default_name(),
            ),
            "job:claimed",
            "claimed producer body",
        ),
        event(2, run, EventPayload::ProducerMessageAdmitted { message_id }),
        event(
            3,
            run,
            EventPayload::ProducerMessagesClaimed {
                message_ids: vec![message_id],
            },
        ),
        event(
            4,
            run,
            EventPayload::ModelTurnCommitted {
                attempt_id: cookie_agent_protocol::AttemptId::new_v7(),
                model_turn_seq: 1,
                resolved_model: wire_model(&current_binding),
                input_through_seq: 2,
                turn: PersistedModelTurn {
                    content: Vec::new(),
                    provider_options: BTreeMap::new(),
                    finish_reason: ModelFinishReason::Stop,
                    usage: Usage::default(),
                    response_metadata: BTreeMap::new(),
                    provider_metadata: BTreeMap::new(),
                    native_replay: None,
                },
                warnings: Vec::new(),
                prefix_fingerprint: None,
            },
        ),
    ];
    let directory = tempfile::tempdir().unwrap();
    let store = crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();

    let history = assemble_full_history(&events, &store, &current_binding, "system").unwrap();
    assert!(
        serde_json::to_string(&history)
            .unwrap()
            .contains("claimed producer body")
    );
    let projection = crate::goal_projection::GoalProducerProjection::from_events(&events);
    assert!(projection.messages[0].consumed);
    assert_eq!(
        projection.messages[0].claims,
        std::collections::HashSet::from([3])
    );
    assert_eq!(projection.claims[&3].message_ids, vec![message_id]);
}

/// The parent's model learns a delegation's result from its tool result or
/// its accepted producer message, never from the `delegation_finished`
/// record, so the result is in history exactly once.
#[test]
fn delegation_finished_records_are_not_history() {
    let producer_invocation = cookie_agent_protocol::InvocationId::new_v7();
    let child = SessionId::new_v7();
    let events = vec![
        producer_accepted_event(
            1,
            ProducerMessageId::new_v7(),
            ProducerOwner::Delegation {
                invocation_id: producer_invocation,
            },
            "delegate-result",
            "producer result",
        ),
        event(
            2,
            RunId::new_v7(),
            EventPayload::DelegationFinished {
                invocation_id: producer_invocation,
                child_session_id: child,
                child_run_id: None,
                status: SessionStatus::Completed,
                reason: None,
                short_id: Some("explore_1a2b3c4d".into()),
                preview: "duplicate".into(),
                total_lines: 1,
            },
        ),
    ];
    let directory = tempfile::tempdir().unwrap();
    let store = crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
    let history = assemble_full_history(&events, &store, &binding(), "system").unwrap();
    let rendered = serde_json::to_string(&history).unwrap();
    assert!(!rendered.contains("duplicate"));
    assert!(!rendered.contains("subagent_notification"));
}

#[test]
fn compaction_preserves_goal_projection_and_unconsumed_producer_input() {
    let run = RunId::new_v7();
    let goal_id = cookie_agent_protocol::GoalId::new_v7();
    let message_id = ProducerMessageId::new_v7();
    let requirements = vec![cookie_agent_protocol::GoalItem {
        description: "Verify retained evidence".into(),
        status: cookie_agent_protocol::GoalRequirementStatus::InProgress,
    }];
    let events = vec![
        event(
            1,
            run,
            EventPayload::GoalActivated {
                goal_id,
                objective: "Keep the durable goal".into(),
                requirements: Vec::new(),
                introduced: false,
                revision: 0,
                selection: None,
            },
        ),
        event(
            2,
            run,
            EventPayload::GoalChecklistRevised {
                goal_id,
                requirements: requirements.clone(),
                revision: 1,
            },
        ),
        producer_accepted_event(
            3,
            message_id,
            ProducerOwner::external(
                cookie_agent_protocol::ProducerSource::plugin("jobs").unwrap(),
                cookie_agent_protocol::ProducerName::default_name(),
            ),
            "pending-before-checkpoint",
            "Exact unconsumed producer evidence",
        ),
        event(4, run, EventPayload::ProducerMessageAdmitted { message_id }),
        event(
            5,
            run,
            EventPayload::ContextCheckpointCommitted {
                commit: summary_commit(
                    "Summary does not contain the goal or evidence",
                    1,
                    4,
                    None,
                    None,
                ),
            },
        ),
    ];
    let directory = tempfile::tempdir().unwrap();
    let store = crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
    let context = assemble_model_context(&events, &store, &binding(), "frozen system").unwrap();
    let rendered = serde_json::to_string(&context.history).unwrap();
    assert!(rendered.contains("Summary does not contain"));
    assert_eq!(
        rendered
            .matches("Exact unconsumed producer evidence")
            .count(),
        1
    );
    let projection = crate::goal_projection::GoalProducerProjection::from_events(&events);
    let goal = projection.goal.unwrap();
    assert_eq!(goal.goal_id, goal_id);
    assert_eq!(goal.objective, "Keep the durable goal");
    assert_eq!(goal.requirements, requirements);
    assert_eq!(goal.revision, 1);
    assert!(
        !projection.messages[0].consumed,
        "a checkpoint is not committed model input coverage"
    );
}

fn user_events(seq: u64, run: RunId, input: &str) -> [StoredEvent; 2] {
    [
        event(
            seq,
            run,
            EventPayload::UserInputSubmitted {
                content: input.into(),
                client_input_id: None,
            },
        ),
        event(
            seq + 1,
            run,
            EventPayload::UserInputApplied {
                user_input_seq: seq,
            },
        ),
    ]
}

fn summary_commit(
    summary: &str,
    source_from_seq: u64,
    source_through_seq: u64,
    recent_from_seq: Option<u64>,
    prior_checkpoint_seq: Option<u64>,
) -> ContextCheckpointCommit {
    let max_summary_bytes = SummaryByteLimit::new(1024).expect("limit");
    ContextCheckpointCommit {
        reason: None,
        context_fresh: false,
        memory_in_summary: false,
        checkpoint: ContextCheckpoint::InternalSummary {
            checkpoint: InternalSummaryCheckpoint::new(
                summary.into(),
                InternalAgentInvocationId::new_v7(),
                InternalAgentRunId::new_v7(),
                max_summary_bytes,
            )
            .expect("checkpoint"),
            native: None,
            folded_tools: Vec::new(),
        },
        boundaries: ContextCheckpointBoundaries {
            source_from_seq,
            source_through_seq,
            recent_from_seq,
            input_through_seq: source_through_seq,
            prior_checkpoint_seq,
        },
        budgets: ContextCheckpointBudgets {
            context_limit_tokens: 100,
            trigger_tokens: 70,
            input_tokens_before: 60,
            input_tokens_after: 20,
            keep_recent_tokens: u64::from(recent_from_seq.is_some()) * 10,
            max_summary_bytes,
        },
    }
}

fn replay_turn_event(binding: &FrozenModelBinding) -> StoredEvent {
    let resolved = wire_model(binding);
    let artifact = NativeReplayArtifact::new(
        SafeCode::new(binding.descriptor.adapter_id.as_str()).expect("adapter id"),
        resolved.selection_fingerprint.clone(),
        NativeContextScope {
            provider_id: resolved.provider_id.clone(),
            model_id: resolved.model_id.clone(),
            resource_id: SafeDisplayText::new("resource").expect("resource"),
        },
        serde_json::json!({"opaque": true}),
    )
    .expect("artifact");
    event(
        1,
        RunId::new_v7(),
        EventPayload::ModelTurnCommitted {
            attempt_id: cookie_agent_protocol::AttemptId::new_v7(),
            model_turn_seq: 1,
            resolved_model: resolved,
            input_through_seq: 1,
            turn: PersistedModelTurn {
                content: vec![
                    PersistedAssistantPart::Reasoning {
                        text: "historical reasoning".into(),
                        metadata: None,
                    },
                    PersistedAssistantPart::Text {
                        text: "answer".into(),
                        metadata: None,
                    },
                ],
                provider_options: BTreeMap::new(),
                finish_reason: ModelFinishReason::Stop,
                usage: Usage::default(),
                response_metadata: BTreeMap::new(),
                provider_metadata: BTreeMap::new(),
                native_replay: Some(artifact),
            },
            warnings: Vec::new(),
            prefix_fingerprint: None,
        },
    )
}

fn reasoning_replay_binding(model_id: &str) -> FrozenModelBinding {
    let mut binding = model_binding_named(model_id);
    binding
        .descriptor
        .capabilities
        .features
        .insert(oven_sdk::Capability::REASONING);
    binding.descriptor.capabilities.replay.reasoning = true;
    binding
}

fn switched_context(current: &FrozenModelBinding) -> super::ModelContext {
    let directory = tempfile::tempdir().expect("tempdir");
    let store =
        crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).expect("store");
    let original = binding();
    assemble_model_context(
        &[replay_turn_event(&original)],
        &store,
        current,
        "System prompt.",
    )
    .expect("switched context")
}

fn context_has_reasoning(context: &super::ModelContext) -> bool {
    let HistoryTurn::Assistant(turn) = &context.history[1] else {
        panic!("assistant turn");
    };
    turn.message
        .content
        .iter()
        .any(|part| matches!(part, oven_sdk::AssistantPart::Reasoning(_)))
}

fn operation() -> PreparedOperationIdentity {
    let digest = PreparedResourceDigest::from_canonical_binding_bytes(b"binding");
    PreparedOperationIdentity::new(
        Sha256Digest::of_bytes(b"args"),
        vec![cookie_agent_protocol::ApprovalCapability {
            action: PermissionAction::READ,
            operation: PreparedCapabilityOperation::new("read:read").expect("operation"),
        }],
        vec![PreparedApprovalResource {
            capability: PermissionAction::READ,
            canonical: PreparedResourceIdentity::new("file:readme").expect("identity"),
            binding_digest: digest,
            binding_lifetime: PreparedBindingLifetime::ProcessLocal,
            boundary: cookie_agent_protocol::ApprovalBoundary::Exact,
            source: cookie_agent_protocol::ApprovalResourceSource::PrimaryOperation,
        }],
        Sha256Digest::of_bytes(b"context"),
    )
    .expect("prepared operation")
}

#[test]
fn normalized_history_keeps_native_artifacts_for_adapter_scoped_replay() {
    let directory = tempfile::tempdir().expect("tempdir");
    let store =
        crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).expect("store");
    let binding = binding();
    let resolved = wire_model(&binding);
    let artifact = NativeReplayArtifact::new(
        SafeCode::new(binding.descriptor.adapter_id.as_str()).expect("adapter id"),
        resolved.selection_fingerprint.clone(),
        NativeContextScope {
            provider_id: resolved.provider_id.clone(),
            model_id: resolved.model_id.clone(),
            resource_id: SafeDisplayText::new("resource").expect("resource"),
        },
        serde_json::json!({"opaque": true}),
    )
    .expect("artifact");
    let turn = PersistedModelTurn {
        content: vec![PersistedAssistantPart::Text {
            text: "answer".into(),
            metadata: None,
        }],
        provider_options: BTreeMap::new(),
        finish_reason: ModelFinishReason::Stop,
        usage: Usage::default(),
        response_metadata: BTreeMap::new(),
        provider_metadata: BTreeMap::new(),
        native_replay: Some(artifact),
    };
    let run = RunId::new_v7();
    let events = vec![event(
        1,
        run,
        EventPayload::ModelTurnCommitted {
            attempt_id: cookie_agent_protocol::AttemptId::new_v7(),
            model_turn_seq: 1,
            resolved_model: resolved,
            input_through_seq: 1,
            turn,
            warnings: Vec::new(),
            prefix_fingerprint: None,
        },
    )];
    let history =
        assemble_full_history(&events, &store, &binding, "System prompt.").expect("history");
    let oven_sdk::HistoryTurn::Assistant(turn) = &history[1] else {
        panic!("assistant turn");
    };
    let replay = turn.finish.native_replay.as_ref().expect("native replay");
    assert_eq!(
        replay.adapter_id().as_str(),
        binding.descriptor.adapter_id.as_str()
    );
    assert_eq!(replay.scope().resource_id.as_str(), "resource");
}

#[test]
fn native_replay_is_reused_across_variants_with_the_same_protocol() {
    let directory = tempfile::tempdir().expect("tempdir");
    let store =
        crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).expect("store");
    let base = binding();
    let resolved = wire_model(&base);
    let artifact = NativeReplayArtifact::new(
        SafeCode::new(base.descriptor.adapter_id.as_str()).expect("adapter id"),
        resolved.selection_fingerprint,
        NativeContextScope {
            provider_id: resolved.provider_id,
            model_id: resolved.model_id,
            resource_id: SafeDisplayText::new("resource").expect("resource"),
        },
        serde_json::json!({"opaque": true}),
    )
    .expect("artifact");
    let run = RunId::new_v7();
    let events = vec![event(
        1,
        run,
        EventPayload::ModelTurnCommitted {
            attempt_id: cookie_agent_protocol::AttemptId::new_v7(),
            model_turn_seq: 1,
            resolved_model: wire_model(&base),
            input_through_seq: 1,
            turn: PersistedModelTurn {
                content: vec![PersistedAssistantPart::Text {
                    text: "answer".into(),
                    metadata: None,
                }],
                provider_options: BTreeMap::new(),
                finish_reason: ModelFinishReason::Stop,
                usage: Usage::default(),
                response_metadata: BTreeMap::new(),
                provider_metadata: BTreeMap::new(),
                native_replay: Some(artifact),
            },
            warnings: Vec::new(),
            prefix_fingerprint: None,
        },
    )];
    let variant = variant_model_binding();
    assert_ne!(base.selection_fingerprint, variant.selection_fingerprint);
    assert_eq!(base.selection.model, variant.selection.model);
    let context = assemble_model_context(&events, &store, &variant, "System prompt.")
        .expect("same-protocol variant reuses native history");
    let oven_sdk::HistoryTurn::Assistant(turn) = &context.history[1] else {
        panic!("assistant turn");
    };
    let replay = turn.finish.native_replay.as_ref().expect("native replay");
    assert_eq!(
        replay.scope().model_id,
        variant.descriptor.identity.model_id
    );
    assert!(context.replay_decisions.is_empty());
    let count = replay_warnings(
        &[OvenReplayDecision {
            history_index: 1,
            disposition: OvenReplayDisposition::Replayed,
        }],
        &variant,
        &context.replay_decisions,
    )
    .count();
    assert_eq!(count, 0);
}

#[test]
fn native_replay_with_adapter_mismatching_persisted_turn_is_discarded() {
    let directory = tempfile::tempdir().expect("tempdir");
    let store =
        crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).expect("store");
    let base = binding();
    let resolved = wire_model(&base);
    // The artifact matches the CURRENT binding's adapter, but the
    // persisted turn was recorded under a different adapter: the payload
    // must never be exposed to an adapter other than the recorded one.
    let artifact = NativeReplayArtifact::new(
        SafeCode::new(base.descriptor.adapter_id.as_str()).expect("adapter id"),
        resolved.selection_fingerprint.clone(),
        NativeContextScope {
            provider_id: resolved.provider_id.clone(),
            model_id: resolved.model_id.clone(),
            resource_id: SafeDisplayText::new("resource").expect("resource"),
        },
        serde_json::json!({"opaque": true}),
    )
    .expect("artifact");
    let mut persisted_resolved = resolved;
    persisted_resolved.adapter_id = cookie_agent_protocol::AdaptorId::ANTHROPIC;
    let events = vec![event(
        1,
        RunId::new_v7(),
        EventPayload::ModelTurnCommitted {
            attempt_id: cookie_agent_protocol::AttemptId::new_v7(),
            model_turn_seq: 1,
            resolved_model: persisted_resolved,
            input_through_seq: 1,
            turn: PersistedModelTurn {
                content: vec![PersistedAssistantPart::Text {
                    text: "answer".into(),
                    metadata: None,
                }],
                provider_options: BTreeMap::new(),
                finish_reason: ModelFinishReason::Stop,
                usage: Usage::default(),
                response_metadata: BTreeMap::new(),
                provider_metadata: BTreeMap::new(),
                native_replay: Some(artifact),
            },
            warnings: Vec::new(),
            prefix_fingerprint: None,
        },
    )];
    let context = assemble_model_context(&events, &store, &base, "System prompt.")
        .expect("mismatched persisted adapter discards artifact");
    let oven_sdk::HistoryTurn::Assistant(turn) = &context.history[1] else {
        panic!("assistant turn");
    };
    assert!(turn.finish.native_replay.is_none());
    assert!(matches!(
        context.replay_decisions.as_slice(),
        [cookie_agent_protocol::ReplayDecision {
            disposition: ReplayDisposition::DiscardedInvalidPayload { .. },
            ..
        }]
    ));
}

#[test]
fn model_switch_to_reasoning_replay_target_keeps_normalized_reasoning() {
    let context = switched_context(&reasoning_replay_binding("fallback-zero"));
    let HistoryTurn::Assistant(turn) = &context.history[1] else {
        panic!("assistant turn");
    };
    assert!(turn.finish.native_replay.is_some());
    assert!(context_has_reasoning(&context));
    assert!(context.replay_decisions.is_empty());
}

#[test]
fn model_switch_keeps_native_replay_but_omits_unsupported_reasoning() {
    let context = switched_context(&model_binding_named("fallback-zero"));
    let HistoryTurn::Assistant(turn) = &context.history[1] else {
        panic!("assistant turn");
    };
    assert!(turn.finish.native_replay.is_some());
    assert!(!context_has_reasoning(&context));
    assert!(
        turn.message
            .content
            .iter()
            .any(|part| matches!(part, oven_sdk::AssistantPart::Text(_)))
    );
}

#[test]
fn cross_protocol_reasoning_replay_target_keeps_normalized_reasoning() {
    let mut current = reasoning_replay_binding("fallback-zero");
    current.descriptor.adapter_id = AdapterId::new("anthropic");
    let context = switched_context(&current);
    assert!(context_has_reasoning(&context));
    assert!(context.replay_decisions.is_empty());
}

#[test]
fn cross_protocol_non_reasoning_target_omits_reasoning() {
    let mut current = model_binding_named("fallback-zero");
    current.descriptor.adapter_id = AdapterId::new("other-protocol");
    let context = switched_context(&current);
    assert!(!context_has_reasoning(&context));
    assert!(context.replay_decisions.is_empty());
}

#[test]
fn cross_provider_reasoning_replay_target_keeps_normalized_reasoning() {
    let mut current = reasoning_replay_binding("fallback-zero");
    let provider_id = ProviderId::new("other").expect("provider");
    current.selection.model = ModelKey::new(
        provider_id.clone(),
        current.selection.model.model_id().clone(),
    )
    .expect("model key");
    current.descriptor.identity.provider_id = oven_sdk::ProviderId::new(provider_id.as_str());
    let context = switched_context(&current);
    assert!(context_has_reasoning(&context));
    assert!(context.replay_decisions.is_empty());
}

#[test]
fn cross_provider_non_reasoning_target_omits_reasoning() {
    let mut current = model_binding_named("fallback-zero");
    let provider_id = ProviderId::new("other").expect("provider");
    current.selection.model = ModelKey::new(
        provider_id.clone(),
        current.selection.model.model_id().clone(),
    )
    .expect("model key");
    current.descriptor.identity.provider_id = oven_sdk::ProviderId::new(provider_id.as_str());
    let context = switched_context(&current);
    assert!(!context_has_reasoning(&context));
    assert!(context.replay_decisions.is_empty());
}

#[test]
fn artifact_with_invalid_source_adapter_attribution_is_discarded() {
    let binding = binding();
    let resolved = wire_model(&binding);
    let artifact = NativeReplayArtifact::new(
        SafeCode::new("vendor.custom-adapter.v2").expect("adapter"),
        resolved.selection_fingerprint.clone(),
        NativeContextScope {
            provider_id: resolved.provider_id.clone(),
            model_id: resolved.model_id.clone(),
            resource_id: SafeDisplayText::new("resource").expect("resource"),
        },
        serde_json::json!({"opaque": true}),
    )
    .expect("artifact");
    let (restored, disposition) = restore_replay(&artifact, &resolved, &binding, None);
    assert!(restored.is_none());
    assert!(matches!(
        disposition,
        Some(ReplayDisposition::DiscardedInvalidPayload { .. })
    ));
}

#[test]
fn identical_foreign_dispositions_on_distinct_history_entries_are_preserved() {
    let binding = binding();
    let foreign = ReplayDisposition::DiscardedForeignAdapter {
        found: SafeCode::new("anthropic").expect("adapter"),
        expected: SafeCode::new(binding.descriptor.adapter_id.as_str()).expect("adapter"),
    };
    let preflight = vec![
        cookie_agent_protocol::ReplayDecision {
            history_index: 1,
            disposition: foreign.clone(),
        },
        cookie_agent_protocol::ReplayDecision {
            history_index: 3,
            disposition: foreign,
        },
    ];
    let warnings = replay_warnings(
        &[
            OvenReplayDecision {
                history_index: 1,
                disposition: OvenReplayDisposition::NoArtifact,
            },
            OvenReplayDecision {
                history_index: 1,
                disposition: OvenReplayDisposition::ReconstructedNormalized,
            },
            OvenReplayDecision {
                history_index: 3,
                disposition: OvenReplayDisposition::NoArtifact,
            },
            OvenReplayDecision {
                history_index: 3,
                disposition: OvenReplayDisposition::ReconstructedNormalized,
            },
        ],
        &binding,
        &preflight,
    )
    .collect::<Vec<_>>();
    assert_eq!(warnings, preflight);
}

#[test]
fn cross_provider_native_replay_is_restored_for_target_validation() {
    let binding = binding();
    let current = wire_model(&binding);
    let provider_id = ProviderId::new("other").expect("provider");
    let model_id = current.model_id.clone();
    let selection = ModelSelection {
        model: ModelKey::new(provider_id.clone(), model_id.clone()).expect("model key"),
        variant: None,
    };
    let found = ResolvedModelRef {
        selection: selection.clone(),
        provider_id: provider_id.clone(),
        model_id: model_id.clone(),
        adapter_id: current.adapter_id,
        selection_fingerprint: Sha256Digest::of_bytes(b"foreign selection"),
    };
    let artifact = NativeReplayArtifact::new(
        SafeCode::new(binding.descriptor.adapter_id.as_str()).expect("adapter"),
        found.selection_fingerprint.clone(),
        NativeContextScope {
            provider_id,
            model_id,
            resource_id: SafeDisplayText::new("resource").expect("resource"),
        },
        serde_json::json!({"opaque": true}),
    )
    .expect("artifact");
    let (restored, disposition) = restore_replay(&artifact, &found, &binding, None);
    assert!(restored.is_some());
    assert!(restored.unwrap().source_wire_model_id().is_none());
    assert!(disposition.is_none());
}

#[test]
fn invalid_same_selection_payload_discards_and_reconstructs() {
    let binding = binding();
    let resolved = wire_model(&binding);
    let artifact = NativeReplayArtifact::new(
        SafeCode::new(binding.descriptor.adapter_id.as_str()).expect("adapter"),
        resolved.selection_fingerprint.clone(),
        NativeContextScope {
            provider_id: resolved.provider_id.clone(),
            model_id: resolved.model_id.clone(),
            resource_id: SafeDisplayText::new("resource").expect("wire resource"),
        },
        serde_json::json!({"semantically":"invalid"}),
    )
    .expect("artifact");
    let (restored, preflight) = restore_replay(&artifact, &resolved, &binding, None);
    assert!(restored.is_some());
    assert!(preflight.is_none());
    let warnings = replay_warnings(
        &[
            OvenReplayDecision {
                history_index: 1,
                disposition: OvenReplayDisposition::DiscardedInvalidPayload {
                    reason: "payload did not match normalized content".into(),
                },
            },
            OvenReplayDecision {
                history_index: 1,
                disposition: OvenReplayDisposition::ReconstructedNormalized,
            },
        ],
        &binding,
        &[],
    )
    .collect::<Vec<_>>();
    assert!(matches!(
        warnings.as_slice(),
        [cookie_agent_protocol::ReplayDecision {
            disposition: ReplayDisposition::DiscardedInvalidPayload { .. },
            ..
        }]
    ));
}

#[test]
fn foreign_scope_replay_decision_is_persisted_as_model_selection() {
    let binding = binding();
    let found = OvenNativeContextScope::new(
        oven_sdk::ProviderId::new("provider"),
        oven_sdk::ModelId::new("one"),
        ResourceId::new("resource-one").expect("resource"),
    )
    .expect("scope");
    let expected = OvenNativeContextScope::new(
        oven_sdk::ProviderId::new("provider"),
        oven_sdk::ModelId::new("two"),
        ResourceId::new("resource-two").expect("resource"),
    )
    .expect("scope");
    let decision = adapter_replay_warning(
        &OvenReplayDecision {
            history_index: 3,
            disposition: OvenReplayDisposition::DiscardedForeignScope {
                found: found.clone(),
                expected,
            },
        },
        &binding,
    )
    .expect("foreign scope warning");
    assert!(matches!(
        &decision.disposition,
        ReplayDisposition::DiscardedForeignModelSelection { found: persisted_found, expected: persisted_expected }
            if persisted_found.model.to_string() == "provider/one"
                && persisted_expected == &binding.selection
    ));
}

#[test]
fn checkpoint_before_new_user_keeps_summary_and_user_live() {
    let directory = tempfile::tempdir().expect("tempdir");
    let store =
        crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).expect("store");
    let binding = binding();
    let run = RunId::new_v7();
    let summary_limit = SummaryByteLimit::new(1024).expect("limit");
    let checkpoint = InternalSummaryCheckpoint::new(
        "predictive summary".into(),
        InternalAgentInvocationId::new_v7(),
        InternalAgentRunId::new_v7(),
        summary_limit,
    )
    .expect("checkpoint");
    let events = vec![
        event(
            1,
            run,
            EventPayload::UserInputSubmitted {
                content: "old compacted input".into(),
                client_input_id: None,
            },
        ),
        event(
            2,
            run,
            EventPayload::ContextCheckpointCommitted {
                commit: ContextCheckpointCommit {
                    reason: None,
                    context_fresh: false,
                    memory_in_summary: false,
                    checkpoint: ContextCheckpoint::InternalSummary {
                        checkpoint,
                        native: None,
                        folded_tools: Vec::new(),
                    },
                    boundaries: ContextCheckpointBoundaries {
                        source_from_seq: 1,
                        source_through_seq: 1,
                        recent_from_seq: None,
                        input_through_seq: 1,
                        prior_checkpoint_seq: None,
                    },
                    budgets: ContextCheckpointBudgets {
                        context_limit_tokens: 100,
                        trigger_tokens: 70,
                        input_tokens_before: 60,
                        input_tokens_after: 5,
                        keep_recent_tokens: 0,
                        max_summary_bytes: summary_limit,
                    },
                },
            },
        ),
        event(
            3,
            run,
            EventPayload::UserInputSubmitted {
                content: "extremely long live user input".into(),
                client_input_id: None,
            },
        ),
        event(4, run, EventPayload::UserInputApplied { user_input_seq: 3 }),
    ];

    assert!(events[1].seq < events[2].seq);
    let context = assemble_model_context(&events, &store, &binding, "System prompt.")
        .expect("assembled context");
    let serialized = serde_json::to_string(&context.history).expect("serialized history");
    assert!(serialized.contains("predictive summary"));
    assert!(serialized.contains("extremely long live user input"));
    assert!(!serialized.contains("old compacted input"));
}

#[test]
fn injected_and_transformed_messages_replay_from_durable_events() {
    let directory = tempfile::tempdir().expect("tempdir");
    let store =
        crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).expect("store");
    let binding = binding();
    let run = RunId::new_v7();
    let events = vec![
        event(
            1,
            run,
            EventPayload::MessageInjected {
                role: cookie_agent_protocol::ExtensionMessageRole::User,
                content: "durable injected context".into(),
            },
        ),
        event(
            2,
            run,
            EventPayload::UserInputTransformed {
                original_content: "original command".into(),
                content: "committed transformed input".into(),
            },
        ),
        event(
            3,
            run,
            EventPayload::UserInputSubmitted {
                content: "committed transformed input".into(),
                client_input_id: None,
            },
        ),
        event(4, run, EventPayload::UserInputApplied { user_input_seq: 3 }),
    ];

    let context = assemble_model_context(&events, &store, &binding, "System prompt.")
        .expect("assembled context");
    let serialized = serde_json::to_string(&context.history).expect("serialized history");
    assert!(serialized.contains("durable injected context"));
    assert!(serialized.contains("committed transformed input"));
    assert!(!serialized.contains("original command"));
}

#[test]
fn native_checkpoint_carries_window_and_drops_pre_checkpoint_history() {
    let directory = tempfile::tempdir().expect("tempdir");
    let store =
        crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).expect("store");
    let mut binding = binding();
    binding.descriptor.capabilities.compaction = oven_sdk::CompactionCapability::Native;
    let run = RunId::new_v7();
    let sdk_window = OvenNativeContextWindow::new(
        AdapterId::new(binding.descriptor.adapter_id.as_str()),
        OvenNativeContextScope::new(
            oven_sdk::ProviderId::new(binding.selection.model.provider_id().as_str()),
            oven_sdk::ModelId::new(binding.selection.model.model_id().as_str()),
            ResourceId::new("native-window-v1").expect("resource"),
        )
        .expect("scope"),
        serde_json::json!({"type": "compaction", "id": "cmp_1"}),
    )
    .expect("SDK window");
    let window =
        super::persist_native_context(sdk_window.clone(), &binding).expect("persisted window");
    let summary_limit = SummaryByteLimit::new(1024).expect("limit");
    let events = vec![
        event(
            1,
            run,
            EventPayload::UserInputSubmitted {
                content: "old compacted input".into(),
                client_input_id: None,
            },
        ),
        event(
            2,
            run,
            EventPayload::ContextCheckpointCommitted {
                commit: ContextCheckpointCommit {
                    reason: None,
                    context_fresh: false,
                    memory_in_summary: false,
                    checkpoint: ContextCheckpoint::NativeWindow { window },
                    boundaries: ContextCheckpointBoundaries {
                        source_from_seq: 1,
                        source_through_seq: 1,
                        recent_from_seq: None,
                        input_through_seq: 1,
                        prior_checkpoint_seq: None,
                    },
                    budgets: ContextCheckpointBudgets {
                        context_limit_tokens: 100,
                        trigger_tokens: 70,
                        input_tokens_before: 60,
                        input_tokens_after: 5,
                        keep_recent_tokens: 0,
                        max_summary_bytes: summary_limit,
                    },
                },
            },
        ),
        event(
            3,
            run,
            EventPayload::UserInputSubmitted {
                content: "live input".into(),
                client_input_id: None,
            },
        ),
        event(4, run, EventPayload::UserInputApplied { user_input_seq: 3 }),
    ];

    let context = assemble_model_context(&events, &store, &binding, "System prompt.")
        .expect("assembled context");
    let serialized = serde_json::to_string(&context.history).expect("serialized history");
    assert!(!serialized.contains("old compacted input"));
    assert!(serialized.contains("live input"));
    assert_eq!(context.native_context, Some(sdk_window));
    let request = oven_sdk::Request::new(context.history)
        .with_native_context(context.native_context.expect("native context"));
    assert!(request.native_context.is_some());
}

#[test]
fn native_checkpoint_does_not_reappend_covered_pending_producer_input() {
    let directory = tempfile::tempdir().expect("tempdir");
    let store =
        crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).expect("store");
    let mut binding = binding();
    binding.descriptor.capabilities.compaction = oven_sdk::CompactionCapability::Native;
    let run = RunId::new_v7();
    let covered_id = ProducerMessageId::new_v7();
    let post_boundary_id = ProducerMessageId::new_v7();
    let sdk_window = OvenNativeContextWindow::new(
        AdapterId::new(binding.descriptor.adapter_id.as_str()),
        OvenNativeContextScope::new(
            oven_sdk::ProviderId::new(binding.selection.model.provider_id().as_str()),
            oven_sdk::ModelId::new(binding.selection.model.model_id().as_str()),
            ResourceId::new("native-producer-window").expect("resource"),
        )
        .expect("scope"),
        serde_json::json!({"type": "compaction", "id": "cmp_producer"}),
    )
    .expect("SDK window");
    let window =
        super::persist_native_context(sdk_window.clone(), &binding).expect("persisted window");
    let summary_limit = SummaryByteLimit::new(1024).expect("limit");
    let mut events = vec![
        run_started_event(1, run, &binding),
        producer_accepted_event(
            2,
            covered_id,
            ProducerOwner::external(
                cookie_agent_protocol::ProducerSource::plugin("jobs").unwrap(),
                cookie_agent_protocol::ProducerName::default_name(),
            ),
            "covered",
            "producer body covered by native window",
        ),
        event(
            3,
            run,
            EventPayload::ProducerMessageAdmitted {
                message_id: covered_id,
            },
        ),
        event(
            4,
            run,
            EventPayload::ProducerMessagesClaimed {
                message_ids: vec![covered_id],
            },
        ),
    ];
    let pre_checkpoint = assemble_model_context(&events, &store, &binding, "System prompt.")
        .expect("pre-checkpoint context");
    let retained = checkpoint_retained_history(&pre_checkpoint.history, &events, None, None);
    events.push(event(
        5,
        run,
        EventPayload::ContextCheckpointCommitted {
            commit: ContextCheckpointCommit {
                reason: None,
                context_fresh: false,
                memory_in_summary: false,
                checkpoint: ContextCheckpoint::NativeWindow { window },
                boundaries: ContextCheckpointBoundaries {
                    source_from_seq: 1,
                    source_through_seq: 4,
                    recent_from_seq: None,
                    input_through_seq: 4,
                    prior_checkpoint_seq: None,
                },
                budgets: ContextCheckpointBudgets {
                    context_limit_tokens: 100,
                    trigger_tokens: 70,
                    input_tokens_before: 60,
                    input_tokens_after: 5,
                    keep_recent_tokens: 0,
                    max_summary_bytes: summary_limit,
                },
            },
        },
    ));

    let compacted = assemble_model_context(&events, &store, &binding, "System prompt.")
        .expect("compacted context");
    assert_eq!(compacted.native_context, Some(sdk_window.clone()));
    assert_eq!(compacted.history, retained);
    assert_eq!(
        crate::runtime::compaction::serialized_fit_request_bytes(&compacted.history, &[])
            .expect("compacted fit bytes"),
        crate::runtime::compaction::serialized_fit_request_bytes(&retained, &[])
            .expect("retained fit bytes")
    );
    assert!(
        !serde_json::to_string(&compacted.history)
            .unwrap()
            .contains("producer body covered by native window")
    );

    events.extend([
        producer_accepted_event(
            6,
            post_boundary_id,
            ProducerOwner::external(
                cookie_agent_protocol::ProducerSource::plugin("jobs").unwrap(),
                cookie_agent_protocol::ProducerName::default_name(),
            ),
            "post-boundary",
            "producer body after native boundary",
        ),
        event(
            7,
            run,
            EventPayload::ProducerMessageAdmitted {
                message_id: post_boundary_id,
            },
        ),
    ]);
    let continued = assemble_model_context(&events, &store, &binding, "System prompt.")
        .expect("continued native context");
    let rendered = serde_json::to_string(&continued.history).unwrap();
    assert!(!rendered.contains("producer body covered by native window"));
    assert_eq!(
        rendered
            .matches("producer body after native boundary")
            .count(),
        1
    );
    assert_eq!(
        continued
            .history
            .iter()
            .filter(|turn| matches!(turn, HistoryTurn::User(_)))
            .count(),
        1
    );

    let projection = GoalProducerProjection::from_events(&events);
    assert_eq!(projection.messages.len(), 2);
    assert_eq!(projection.messages[0].claims, HashSet::from([4]));
    assert!(!projection.messages[0].consumed);
    assert!(!projection.messages[0].consumption_recorded);
    assert_eq!(projection.messages[1].admission, Some((run, 7)));
    assert!(!projection.messages[1].consumed);

    // A window alone carries no summary: the next summary reads the events
    // it covers from the log.
    assert!(!compaction_tail_candidates(&events).is_empty());
    let prefix = compaction_prefix_history(&events, &store, &binding, "System prompt.", Some(7))
        .expect("summary prefix over a window alone");
    let prefix = serde_json::to_string(&prefix).unwrap();
    assert!(prefix.contains("producer body covered by native window"));
    assert!(!prefix.contains("producer body after native boundary"));
}

#[test]
fn projected_summary_matches_persisted_checkpoint_replay() {
    let directory = tempfile::tempdir().expect("tempdir");
    let store =
        crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).expect("store");
    let binding = binding();
    let run = RunId::new_v7();
    let mut events = Vec::from(user_events(1, run, "discarded"));
    events.extend(user_events(3, run, "retained tail"));

    let projected = project_summary_context(
        &events,
        &store,
        &binding,
        "System prompt.",
        4,
        Some(3),
        ("projected summary", SummaryFrame::Compaction),
        None,
    )
    .expect("projection");
    events.push(event(
        5,
        run,
        EventPayload::ContextCheckpointCommitted {
            commit: ContextCheckpointCommit {
                context_fresh: true,
                memory_in_summary: false,
                ..summary_commit("projected summary", 1, 4, Some(3), None)
            },
        },
    ));
    let replayed = assemble_model_context(&events, &store, &binding, "System prompt.")
        .expect("persisted replay");

    assert_eq!(projected.history, replayed.history);
    assert_eq!(projected.replay_decisions, replayed.replay_decisions);
}

#[test]
fn compaction_prefix_uses_current_agent_md_across_run_boundary() {
    let directory = tempfile::tempdir().expect("tempdir");
    let store =
        crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).expect("store");
    let binding = binding();
    let run_a = RunId::new_v7();
    let run_b = RunId::new_v7();
    let run_started = |seq, run| run_started_event(seq, run, &binding);
    let agent_md = |seq, run, content: &str| {
        event(
            seq,
            run,
            EventPayload::AgentMdLoaded {
                project: None,
                attachment: cookie_agent_protocol::AttachmentName::new("local").unwrap(),
                entries: vec![AgentMdEntry {
                    source: SafeDisplayText::new("/workspace/AGENTS.md").unwrap(),
                    content: content.into(),
                    byte_length: content.len() as u64,
                }],
                user: false,
                workspace: None,
                in_place: false,
            },
        )
    };
    for current_instructions in [Some("run B instructions"), None] {
        let mut events = vec![
            run_started(1, run_a),
            agent_md(2, run_a, "stale run A instructions"),
        ];
        events.extend(user_events(3, run_a, "discarded run A user"));
        let mut assistant = replay_turn_event(&binding);
        assistant.seq = 5;
        assistant.run_id = Some(run_a);
        events.push(assistant);
        events.push(run_started(6, run_b));
        if let Some(instructions) = current_instructions {
            events.push(agent_md(7, run_b, instructions));
        }
        events.extend(user_events(8, run_b, "retained run B user"));
        assert!(compaction_tail_candidates(&events).contains(&5));

        let prefix = compaction_prefix_history(&events, &store, &binding, "system", Some(5))
            .expect("cross-run summarizer prefix");
        let encoded = serde_json::to_string(&prefix).unwrap();
        assert!(!encoded.contains("stale run A instructions"), "{encoded}");
        assert_eq!(
            encoded.contains("run B instructions"),
            current_instructions.is_some()
        );
        assert!(encoded.contains("discarded run A user"));
        assert!(!encoded.contains("retained run B user"));
        assert!(!encoded.contains("historical reasoning"));

        let projected = project_summary_context(
            &events,
            &store,
            &binding,
            "system",
            9,
            Some(5),
            ("summary", SummaryFrame::Compaction),
            None,
        )
        .expect("projected checkpoint");
        let encoded = serde_json::to_string(&projected.history).unwrap();
        assert!(!encoded.contains("stale run A instructions"));
        assert_eq!(
            encoded.contains("run B instructions"),
            current_instructions.is_some()
        );
        let summary_index = 1 + usize::from(current_instructions.is_some());
        assert!(
            serde_json::to_string(&projected.history[summary_index])
                .unwrap()
                .contains("<summary>")
        );
        events.push(event(
            10,
            run_b,
            EventPayload::ContextCheckpointCommitted {
                commit: summary_commit("summary", 1, 9, Some(5), None),
            },
        ));
        let replayed = assemble_model_context(&events, &store, &binding, "system").unwrap();
        assert_eq!(projected.history, replayed.history);
        assert_eq!(projected.replay_decisions, replayed.replay_decisions);
    }
}

/// A coming checkpoint pins no skill: one in its kept range stays where it
/// was loaded, after the summary, and once (forever sessions spec, section
/// 5.2).
#[test]
fn summary_projection_orders_and_deduplicates_pinned_context() {
    let directory = tempfile::tempdir().expect("tempdir");
    let store =
        crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).expect("store");
    let binding = binding();
    let run = RunId::new_v7();
    let mut events = vec![
        event(
            1,
            run,
            EventPayload::AgentMdLoaded {
                project: None,
                attachment: cookie_agent_protocol::AttachmentName::new("local").unwrap(),
                entries: vec![AgentMdEntry {
                    source: SafeDisplayText::new("/workspace/AGENTS.md").unwrap(),
                    content: "pinned agent rules".into(),
                    byte_length: 18,
                }],
                user: false,
                workspace: None,
                in_place: false,
            },
        ),
        event(
            2,
            run,
            EventPayload::SkillLoaded {
                name: "tail-skill".into(),
                rendered_body: "pinned skill body".into(),
                source_path: "/tail-skill/SKILL.md".into(),
                args: String::new(),
                base_dir: "/tail-skill".into(),
                supporting_files: Vec::new(),
            },
        ),
    ];
    events.extend(user_events(3, run, "tail user"));

    let context = project_summary_context(
        &events,
        &store,
        &binding,
        "system",
        4,
        Some(2),
        ("summary", SummaryFrame::Compaction),
        None,
    )
    .expect("projection");
    let turns = context
        .history
        .iter()
        .map(|turn| serde_json::to_string(turn).unwrap())
        .collect::<Vec<_>>();
    assert!(turns[1].contains("pinned agent rules"));
    assert!(turns[2].contains("<summary>\\nsummary"));
    assert!(turns[3].contains("pinned skill body"));
    assert!(turns[4].contains("tail user"));
    let encoded = turns.join("\n");
    assert_eq!(encoded.matches("pinned agent rules").count(), 1);
    assert_eq!(encoded.matches("pinned skill body").count(), 1);
}

#[test]
fn repeated_checkpoint_skips_old_tail_as_first_candidate_but_summarizes_it() {
    let directory = tempfile::tempdir().expect("tempdir");
    let store =
        crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).expect("store");
    let binding = binding();
    let run = RunId::new_v7();
    let mut events = Vec::from(user_events(1, run, "first discarded"));
    events.extend(user_events(3, run, "old retained tail"));
    events.push(event(
        5,
        run,
        EventPayload::ContextCheckpointCommitted {
            commit: summary_commit("first summary", 1, 4, Some(3), None),
        },
    ));
    events.extend(user_events(6, run, "new retained tail"));

    assert_eq!(compaction_tail_candidates(&events), vec![6]);
    let prefix = compaction_prefix_history(&events, &store, &binding, "system", Some(6))
        .expect("summary prefix");
    let prefix = serde_json::to_string(&prefix).unwrap();
    assert!(prefix.contains("first summary"));
    assert!(prefix.contains("old retained tail"));
    assert!(!prefix.contains("new retained tail"));

    events.push(event(
        8,
        run,
        EventPayload::ContextCheckpointCommitted {
            commit: summary_commit("second summary", 3, 7, Some(6), Some(5)),
        },
    ));
    let replayed = assemble_model_context(&events, &store, &binding, "system")
        .expect("second checkpoint replay");
    let replayed = serde_json::to_string(&replayed.history).unwrap();
    assert!(replayed.contains("second summary"));
    assert!(replayed.contains("new retained tail"));
    assert!(!replayed.contains("first summary"));
    assert!(!replayed.contains("old retained tail"));
}

#[test]
fn tail_candidates_do_not_split_queued_user_application() {
    let run = RunId::new_v7();
    let mut events = Vec::from(user_events(1, run, "older prefix"));
    events.push(event(
        3,
        run,
        EventPayload::UserInputSubmitted {
            content: "queued input".into(),
            client_input_id: None,
        },
    ));
    events.push(event(
        4,
        run,
        EventPayload::MessageInjected {
            role: cookie_agent_protocol::ExtensionMessageRole::Assistant,
            content: "interleaved assistant".into(),
        },
    ));
    events.push(event(
        5,
        run,
        EventPayload::UserInputApplied { user_input_seq: 3 },
    ));
    events.extend(user_events(6, run, "newest input"));
    assert_eq!(compaction_tail_candidates(&events), vec![3, 6]);
}

#[test]
fn tail_candidates_stop_at_pending_tool_group_until_late_termination() {
    let directory = tempfile::tempdir().expect("tempdir");
    let store =
        crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).expect("store");
    let binding = binding();
    let run = RunId::new_v7();
    let tool_call_id = ToolCallId::new_v7();
    let model_call_id = ModelCallId::new("pending-call").unwrap();
    let owner = AssistantToolCallRef {
        model_turn_seq: 1,
        content_index: 0,
        model_call_id: model_call_id.clone(),
        provider_item_id: None,
    };
    let mut events = Vec::from(user_events(1, run, "before tool"));
    events.push(event(
        3,
        run,
        EventPayload::ModelTurnCommitted {
            attempt_id: cookie_agent_protocol::AttemptId::new_v7(),
            model_turn_seq: 1,
            resolved_model: wire_model(&binding),
            input_through_seq: 2,
            turn: PersistedModelTurn {
                content: vec![PersistedAssistantPart::ToolCall {
                    id: model_call_id,
                    provider_item_id: None,
                    name: SafeCode::new("read").unwrap(),
                    input: serde_json::json!({}),
                    raw_input: None,
                    metadata: None,
                }],
                provider_options: BTreeMap::new(),
                finish_reason: ModelFinishReason::ToolCalls,
                usage: Usage::default(),
                response_metadata: BTreeMap::new(),
                provider_metadata: BTreeMap::new(),
                native_replay: None,
            },
            warnings: Vec::new(),
            prefix_fingerprint: None,
        },
    ));
    events.push(event(
        4,
        run,
        EventPayload::ToolCallStarted {
            start: ToolCallStart {
                background: false,
                output: Default::default(),
                tool_call_id,
                owner: owner.clone(),
                presentation: crate::test_support::base_presentation(PreparedPresentation::new(
                    SafeDisplayText::new("pending").unwrap(),
                    None,
                )),
                operation_fingerprint: OperationFingerprint::from_prepared_operation(&operation()),
            },
        },
    ));
    events.extend(user_events(5, run, "after pending tool"));
    assert_eq!(compaction_tail_candidates(&events), vec![3]);

    events.push(event(
        7,
        run,
        EventPayload::ToolCallTerminated {
            termination: ToolCallTermination {
                tool_call_id,
                owner,
                outcome: ToolTerminationOutcome::Completed,
                result: Some(PersistedToolResult {
                    display: Vec::new(),
                    background: None,
                    retained_output: None,
                    title: SafeDisplayText::new("late result").unwrap(),
                    output: "late tool output".into(),
                    metadata: serde_json::Value::Null,
                    attachments: Vec::new(),
                    additional_messages: Vec::new(),
                    loaded_tools: Vec::new(),
                }),
                error: None,
                presentation: None,
            },
        },
    ));
    assert_eq!(compaction_tail_candidates(&events), vec![3]);
    events.extend(user_events(8, run, "after late termination"));
    assert_eq!(compaction_tail_candidates(&events), vec![3, 8]);
    for recent_from_seq in [None, Some(3)] {
        let replay = project_summary_context(
            &events,
            &store,
            &binding,
            "system",
            6,
            recent_from_seq,
            ("summary", SummaryFrame::Compaction),
            None,
        )
        .expect("late termination replay");
        let encoded = serde_json::to_string(&replay.history).unwrap();
        assert!(encoded.contains("late tool output"));
        let result_index = replay
            .history
            .iter()
            .position(|turn| matches!(turn, HistoryTurn::Tool(_)))
            .expect("late tool result");
        assert!(matches!(
            replay.history[result_index - 1],
            HistoryTurn::Assistant(_)
        ));
        oven_sdk::Request::new(replay.history)
            .validate_for(&binding.descriptor.capabilities)
            .expect("paired late result");
    }
}

#[test]
fn assembled_tool_transcript_snapshot_is_stable() {
    let directory = tempfile::tempdir().expect("tempdir");
    let artifact_path = directory.path().join("artifacts");
    let store = crate::ArtifactRouter::open_flat(artifact_path.clone()).expect("store");
    let binding = binding();
    let resolved = wire_model(&binding);
    let run = RunId(uuid::Uuid::from_u128(2));
    let call = ToolCallId(uuid::Uuid::from_u128(8));
    let owner = AssistantToolCallRef {
        model_turn_seq: 1,
        content_index: 0,
        model_call_id: ModelCallId::new("provider-call").expect("model call id"),
        provider_item_id: None,
    };
    let result = PersistedToolResult {
        display: Vec::new(),
        background: None,
        retained_output: None,
        title: SafeDisplayText::new("Read README.md").expect("title"),
        output: "contents".into(),
        metadata: serde_json::json!({}),
        attachments: Vec::new(),
        additional_messages: vec![
            ToolEmittedMessage::new(
                ToolEmittedMessageRole::System,
                vec![ToolEmittedContent::Text("emitted system context".into())],
            )
            .expect("system emission"),
            ToolEmittedMessage::new(
                ToolEmittedMessageRole::User,
                vec![ToolEmittedContent::Text("emitted user context".into())],
            )
            .expect("user emission"),
        ],
        loaded_tools: Vec::new(),
    };
    let termination = EventPayload::ToolCallTerminated {
        termination: ToolCallTermination {
            tool_call_id: call,
            owner: owner.clone(),
            outcome: ToolTerminationOutcome::Completed,
            result: Some(result),
            error: None,
            presentation: None,
        },
    };
    let mut events = vec![
        event(
            1,
            run,
            EventPayload::UserInputSubmitted {
                content: "inspect the workspace".into(),
                client_input_id: None,
            },
        ),
        event(2, run, EventPayload::UserInputApplied { user_input_seq: 1 }),
        event(
            3,
            run,
            EventPayload::ModelTurnCommitted {
                attempt_id: cookie_agent_protocol::AttemptId::new_v7(),
                model_turn_seq: 1,
                resolved_model: resolved,
                input_through_seq: 1,
                turn: PersistedModelTurn {
                    content: vec![PersistedAssistantPart::ToolCall {
                        id: owner.model_call_id.clone(),
                        provider_item_id: None,
                        name: SafeCode::new("read").expect("tool name"),
                        input: serde_json::json!({"path":"README.md"}),
                        raw_input: None,
                        metadata: None,
                    }],
                    provider_options: BTreeMap::new(),
                    finish_reason: ModelFinishReason::ToolCalls,
                    usage: Usage::default(),
                    response_metadata: BTreeMap::new(),
                    provider_metadata: BTreeMap::new(),
                    native_replay: None,
                },
                warnings: Vec::new(),
                prefix_fingerprint: None,
            },
        ),
        event(
            4,
            run,
            EventPayload::ToolCallStarted {
                start: ToolCallStart {
                    background: false,
                    output: Default::default(),
                    tool_call_id: call,
                    owner: owner.clone(),
                    presentation: crate::test_support::base_presentation(
                        PreparedPresentation::new(
                            SafeDisplayText::new("Read README.md").expect("title"),
                            Some(BoundedDisplayText::new("README.md").expect("argument")),
                        ),
                    ),
                    operation_fingerprint: OperationFingerprint::from_prepared_operation(
                        &operation(),
                    ),
                },
            },
        ),
        event(5, run, termination.clone()),
        event(6, run, termination),
        event(
            7,
            run,
            EventPayload::ModelTurnCommitted {
                attempt_id: cookie_agent_protocol::AttemptId::new_v7(),
                model_turn_seq: 2,
                resolved_model: wire_model(&binding),
                input_through_seq: 6,
                turn: PersistedModelTurn {
                    content: vec![PersistedAssistantPart::Text {
                        text: "next assistant".into(),
                        metadata: None,
                    }],
                    provider_options: BTreeMap::new(),
                    finish_reason: ModelFinishReason::Stop,
                    usage: Usage::default(),
                    response_metadata: BTreeMap::new(),
                    provider_metadata: BTreeMap::new(),
                    native_replay: None,
                },
                warnings: Vec::new(),
                prefix_fingerprint: None,
            },
        ),
    ];
    let history = assemble_full_history(&events, &store, &binding, "System prompt.")
        .expect("assembled history");
    drop(store);
    let restarted_store =
        crate::ArtifactRouter::open_flat(artifact_path.clone()).expect("restarted store");
    let replayed = assemble_full_history(&events, &restarted_store, &binding, "System prompt.")
        .expect("replayed history");
    assert_eq!(history, replayed);
    assert!(matches!(history[3], HistoryTurn::Tool(_)));
    assert!(matches!(history[4], HistoryTurn::User(_)));
    assert!(matches!(history[5], HistoryTurn::User(_)));
    assert!(matches!(history[6], HistoryTurn::Assistant(_)));
    let encoded = serde_json::to_string(&history).expect("history JSON");
    assert!(encoded.contains(TOOL_EMITTED_SYSTEM_USER_MARKER));
    assert_eq!(encoded.matches("emitted user context").count(), 1);
    assert_eq!(encoded.matches("emitted system context").count(), 1);
    oven_sdk::Request::new(history.clone())
        .validate_for(&binding.descriptor.capabilities)
        .expect("user history may follow a paired tool result");
    insta::with_settings!({ prepend_module_to_snapshot => false }, {
        insta::assert_json_snapshot!(
            "cookie_agent_engine__tests__assembled_tool_transcript_snapshot_is_stable",
            history
        );
    });

    // Cancellation alone (or a success-looking display) is not evidence that an
    // opt-out result finished. The terminal commit's lifecycle reason is required.
    for finalized in [false, true] {
        let mut cancelled = events.clone();
        for event in &mut cancelled {
            if let EventPayload::ToolCallTerminated { termination } = &mut event.payload {
                termination.outcome = ToolTerminationOutcome::Cancelled;
                termination.error = Some(cookie_agent_protocol::SafeToolError {
                    code: SafeCode::new(if finalized {
                        crate::runtime::CANCELLED_AFTER_COMPLETION
                    } else {
                        "execution_failed"
                    })
                    .unwrap(),
                    message: cookie_agent_protocol::SafeErrorMessage::new("cancelled").unwrap(),
                });
                let result = termination.result.as_mut().unwrap();
                assert!(result.retained_output.is_none());
                result.display =
                    cookie_agent_protocol::text_display("looks successfully completed");
            }
        }
        let history =
            assemble_full_history(&cancelled, &restarted_store, &binding, "System prompt.")
                .unwrap();
        let encoded = serde_json::to_string(&history).unwrap();
        assert_eq!(encoded.contains("contents"), finalized);
        assert_eq!(encoded.contains("emitted user context"), finalized);
        assert_eq!(encoded.contains("emitted system context"), finalized);
        assert!(!encoded.contains("looks successfully completed"));
        assert!(
            history
                .iter()
                .filter_map(|turn| match turn {
                    HistoryTurn::Tool(message) => Some(&message.results),
                    _ => None,
                })
                .flatten()
                .all(|result| result.is_error)
        );
    }

    let (retained, _) = restarted_store
        .retain(crate::test_session_id(), b"contents")
        .expect("retain output");
    events.push(event(
        8,
        run,
        EventPayload::ContextCheckpointCommitted {
            commit: summary_commit("tool checkpoint", 1, 7, Some(3), None),
        },
    ));
    events.push(event(
        9,
        run,
        EventPayload::ToolOutputElided {
            tool_call_id: call,
            original_bytes: 8,
            retained,
        },
    ));
    let elided = assemble_full_history(&events, &restarted_store, &binding, "System prompt.")
        .expect("elided history");
    drop(restarted_store);
    let restarted_store = crate::ArtifactRouter::open_flat(artifact_path).expect("second restart");
    let replayed_elision =
        assemble_full_history(&events, &restarted_store, &binding, "System prompt.")
            .expect("replayed elision");
    assert_eq!(elided, replayed_elision);
    let encoded = serde_json::to_string(&elided).expect("elided history JSON");
    assert!(!encoded.contains("emitted system context"));
    assert!(!encoded.contains("emitted user context"));
    assert!(encoded.contains("2 tool-emitted message(s) were elided"));

    let prefix = compaction_prefix_history(
        &events,
        &restarted_store,
        &binding,
        "System prompt.",
        Some(7),
    )
    .expect("elided compaction prefix");
    let encoded = serde_json::to_string(&prefix).expect("prefix JSON");
    assert!(!encoded.contains("contents"));
    assert!(encoded.contains("2 tool-emitted message(s) were elided"));
}

#[test]
fn aborted_committed_turn_keeps_its_partial_text_and_gains_an_interrupt_marker() {
    let binding = binding();
    let resolved = wire_model(&binding);
    let run = RunId::new_v7();
    let events = [
        run_started_event(1, run, &binding),
        event(
            2,
            run,
            EventPayload::ModelTurnCommitted {
                attempt_id: cookie_agent_protocol::AttemptId::new_v7(),
                model_turn_seq: 1,
                resolved_model: resolved,
                input_through_seq: 1,
                turn: PersistedModelTurn {
                    content: vec![PersistedAssistantPart::Text {
                        text: "partial answer".into(),
                        metadata: None,
                    }],
                    provider_options: BTreeMap::new(),
                    finish_reason: ModelFinishReason::Aborted,
                    usage: Usage::default(),
                    response_metadata: BTreeMap::new(),
                    provider_metadata: BTreeMap::new(),
                    native_replay: None,
                },
                warnings: Vec::new(),
                prefix_fingerprint: None,
            },
        ),
    ];
    let directory = tempfile::tempdir().expect("tempdir");
    let store =
        crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).expect("store");
    let context = assemble_model_context(&events, &store, &binding, "System prompt.")
        .expect("interrupted context");
    let HistoryTurn::Assistant(assistant) = &context.history[1] else {
        panic!("the partial turn survives as an assistant turn");
    };
    assert_eq!(
        assistant.finish.finish_reason,
        super::FinishReason::Aborted,
        "the interrupted turn keeps its finish reason"
    );
    let HistoryTurn::User(marker) = &context.history[2] else {
        panic!("the interrupted turn is annotated for the next request");
    };
    assert_eq!(
        serde_json::to_string(marker).expect("marker JSON"),
        serde_json::to_string(&super::user_text(INTERRUPTED_TURN_MARKER)).expect("marker JSON")
    );
    let encoded = serde_json::to_string(&context.history).expect("history JSON");
    assert_eq!(encoded.matches("partial answer").count(), 1);
}

#[test]
fn provider_cancelled_turn_gains_no_interrupt_marker() {
    // Chat Completions providers may report a `cancelled` finish themselves;
    // only the engine's salvage (`Aborted`) is an interrupt.
    let binding = binding();
    let resolved = wire_model(&binding);
    let run = RunId::new_v7();
    let events = [
        run_started_event(1, run, &binding),
        event(
            2,
            run,
            EventPayload::ModelTurnCommitted {
                attempt_id: cookie_agent_protocol::AttemptId::new_v7(),
                model_turn_seq: 1,
                resolved_model: resolved,
                input_through_seq: 1,
                turn: PersistedModelTurn {
                    content: vec![PersistedAssistantPart::Text {
                        text: "provider stopped here".into(),
                        metadata: None,
                    }],
                    provider_options: BTreeMap::new(),
                    finish_reason: ModelFinishReason::Cancelled,
                    usage: Usage::default(),
                    response_metadata: BTreeMap::new(),
                    provider_metadata: BTreeMap::new(),
                    native_replay: None,
                },
                warnings: Vec::new(),
                prefix_fingerprint: None,
            },
        ),
    ];
    let directory = tempfile::tempdir().expect("tempdir");
    let store =
        crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).expect("store");
    let context = assemble_model_context(&events, &store, &binding, "System prompt.")
        .expect("cancelled context");
    assert_eq!(context.history.len(), 2, "{:?}", context.history);
    assert!(matches!(context.history[1], HistoryTurn::Assistant(_)));
    let encoded = serde_json::to_string(&context.history).expect("history JSON");
    assert!(!encoded.contains(INTERRUPTED_TURN_MARKER));
}

#[test]
fn aborted_reasoning_only_turn_is_skipped_without_an_interrupt_marker() {
    // The target cannot replay provider reasoning, so `restore_turn_with_store`
    // drops the only part the aborted commit carried. The resulting empty
    // assistant turn — and the marker that would annotate it — must not reach
    // history.
    let binding = binding();
    let resolved = wire_model(&binding);
    let run = RunId::new_v7();
    let events = [
        run_started_event(1, run, &binding),
        event(
            2,
            run,
            EventPayload::ModelTurnCommitted {
                attempt_id: cookie_agent_protocol::AttemptId::new_v7(),
                model_turn_seq: 1,
                resolved_model: resolved,
                input_through_seq: 1,
                turn: PersistedModelTurn {
                    content: vec![PersistedAssistantPart::Reasoning {
                        text: "hidden reasoning".into(),
                        metadata: None,
                    }],
                    provider_options: BTreeMap::new(),
                    finish_reason: ModelFinishReason::Aborted,
                    usage: Usage::default(),
                    response_metadata: BTreeMap::new(),
                    provider_metadata: BTreeMap::new(),
                    native_replay: None,
                },
                warnings: Vec::new(),
                prefix_fingerprint: None,
            },
        ),
    ];
    let directory = tempfile::tempdir().expect("tempdir");
    let store =
        crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).expect("store");
    let context = assemble_model_context(&events, &store, &binding, "System prompt.")
        .expect("interrupted context");
    assert_eq!(
        context.history.len(),
        1,
        "only the system turn survives: {:?}",
        context.history
    );
    assert!(matches!(context.history[0], HistoryTurn::System(_)));
    let encoded = serde_json::to_string(&context.history).expect("history JSON");
    assert!(!encoded.contains(INTERRUPTED_TURN_MARKER));
    assert!(!encoded.contains("hidden reasoning"));
}

fn aborted_salvage_context(
    binding: &FrozenModelBinding,
    content: Vec<PersistedAssistantPart>,
) -> super::ModelContext {
    let run = RunId::new_v7();
    let events = [
        run_started_event(1, run, binding),
        event(
            2,
            run,
            EventPayload::ModelTurnCommitted {
                attempt_id: cookie_agent_protocol::AttemptId::new_v7(),
                model_turn_seq: 1,
                resolved_model: wire_model(binding),
                input_through_seq: 1,
                turn: PersistedModelTurn {
                    content,
                    provider_options: BTreeMap::new(),
                    finish_reason: ModelFinishReason::Aborted,
                    usage: Usage::default(),
                    response_metadata: BTreeMap::new(),
                    provider_metadata: BTreeMap::new(),
                    native_replay: None,
                },
                warnings: Vec::new(),
                prefix_fingerprint: None,
            },
        ),
    ];
    let directory = tempfile::tempdir().expect("tempdir");
    let store =
        crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).expect("store");
    assemble_model_context(&events, &store, binding, "System prompt.").expect("salvage context")
}

#[test]
fn aborted_salvage_drops_its_reasoning_even_when_the_target_replays_reasoning() {
    // An interrupt cut the stream before the provider sealed the reasoning
    // (Anthropic's signature), so the salvage has no native artifact. A target
    // that replays reasoning must not receive it: Anthropic would drop it with
    // a warning on every later request.
    let binding = reasoning_replay_binding("fallback-zero");
    let reasoning = || PersistedAssistantPart::Reasoning {
        text: "unsealed reasoning".into(),
        metadata: None,
    };

    let context = aborted_salvage_context(&binding, vec![reasoning(), reasoning()]);
    assert_eq!(
        context.history.len(),
        1,
        "only the system turn survives: {:?}",
        context.history
    );
    assert!(context.replay_decisions.is_empty());

    let context = aborted_salvage_context(
        &binding,
        vec![
            reasoning(),
            PersistedAssistantPart::Text {
                text: "partial answer".into(),
                metadata: None,
            },
        ],
    );
    let encoded = serde_json::to_string(&context.history).expect("history JSON");
    assert!(!encoded.contains("unsealed reasoning"));
    assert_eq!(encoded.matches("partial answer").count(), 1);
    assert!(matches!(context.history[1], HistoryTurn::Assistant(_)));
    assert!(encoded.contains(INTERRUPTED_TURN_MARKER));
}

#[test]
fn agent_md_replay_keeps_the_latest_event_per_attachment() {
    let run = RunId::new_v7();
    let loaded = |seq, attachment: &str, content: &str| {
        event(
            seq,
            run,
            EventPayload::AgentMdLoaded {
                project: None,
                attachment: cookie_agent_protocol::AttachmentName::new(attachment).unwrap(),
                entries: vec![AgentMdEntry {
                    source: SafeDisplayText::new("AGENTS.md").unwrap(),
                    content: content.into(),
                    byte_length: content.len() as u64,
                }],
                user: false,
                workspace: None,
                in_place: false,
            },
        )
    };
    let events = [
        run_started_event(1, run, &binding()),
        loaded(2, "local_web", "stale local rules"),
        loaded(3, "labpc_api", "labpc rules"),
        loaded(4, "local_web", "local rules"),
    ];
    let events = events.iter().collect::<Vec<_>>();
    let latest = super::latest_agent_md_events(&events);
    assert_eq!(
        latest.iter().map(|event| event.seq).collect::<Vec<_>>(),
        [3, 4]
    );

    // Several attachments: each file names the attachment it came from.
    let rendered = super::agent_md_turn(&[
        super::AgentMdSource {
            attachment: "labpc_api",
            project: false,
            user: false,
            workspace: None,
            entries: &[AgentMdEntry {
                source: SafeDisplayText::new("AGENTS.md").unwrap(),
                content: "labpc rules".into(),
                byte_length: 11,
            }],
        },
        super::AgentMdSource {
            attachment: "local_web",
            project: false,
            user: false,
            workspace: None,
            entries: &[AgentMdEntry {
                source: SafeDisplayText::new("AGENTS.md").unwrap(),
                content: "local rules".into(),
                byte_length: 11,
            }],
        },
    ]);
    assert!(rendered.contains("<contents from=\"AGENTS.md\" runtime=\"labpc_api\">\nlabpc rules"));
    assert!(rendered.contains("<contents from=\"AGENTS.md\" runtime=\"local_web\">\nlocal rules"));
}

fn memory_event(seq: u64, run: RunId, body: Option<&str>) -> StoredEvent {
    let snapshot = match body {
        Some(body) => cookie_agent_protocol::MemorySnapshot {
            delegated: true,
            agent: Some(cookie_agent_protocol::MemorySnapshotAgent {
                agent: cookie_agent_protocol::AgentId::new("reviewer").unwrap(),
                memory: Some(cookie_agent_protocol::MemorySnapshotMemory {
                    description: "Reviews".into(),
                    keywords: Vec::new(),
                    body: body.into(),
                    status: cookie_agent_protocol::MemoryDocumentStatus::default(),
                }),
                omitted: false,
                listed: None,
            }),
            ..cookie_agent_protocol::MemorySnapshot::default()
        },
        None => cookie_agent_protocol::MemorySnapshot::unavailable(),
    };
    event(
        seq,
        run,
        EventPayload::MemoryLoaded {
            snapshot,
            in_place: false,
        },
    )
}

fn agent_md_event(seq: u64, run: RunId, content: &str) -> StoredEvent {
    event(
        seq,
        run,
        EventPayload::AgentMdLoaded {
            project: None,
            attachment: cookie_agent_protocol::AttachmentName::new("local").unwrap(),
            entries: vec![AgentMdEntry {
                source: SafeDisplayText::new("/workspace/AGENTS.md").unwrap(),
                content: content.into(),
                byte_length: content.len() as u64,
            }],
            user: false,
            workspace: None,
            in_place: false,
        },
    )
}

fn skill_loaded_event(seq: u64, run: RunId, body: &str) -> StoredEvent {
    event(
        seq,
        run,
        EventPayload::SkillLoaded {
            name: "pinned".into(),
            rendered_body: body.into(),
            source_path: "/pinned/SKILL.md".into(),
            args: String::new(),
            base_dir: "/pinned".into(),
            supporting_files: Vec::new(),
        },
    )
}

fn turn_texts(history: &[HistoryTurn]) -> Vec<String> {
    history
        .iter()
        .map(|turn| serde_json::to_string(turn).unwrap())
        .collect()
}

#[test]
fn the_latest_memory_snapshot_sits_after_agent_md_and_before_skills() {
    let directory = tempfile::tempdir().expect("tempdir");
    let store =
        crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).expect("store");
    let binding = binding();
    let run = RunId::new_v7();
    let mut events = vec![
        skill_loaded_event(1, run, "pinned skill body"),
        memory_event(2, run, Some("old lessons")),
        agent_md_event(3, run, "workspace rules"),
        memory_event(4, run, Some("current lessons")),
    ];
    events.extend(user_events(5, run, "the question"));
    let history = assemble_model_context(&events, &store, &binding, "system")
        .unwrap()
        .history;
    let turns = turn_texts(&history);
    assert!(turns[1].contains("workspace rules"), "{turns:?}");
    assert!(turns[2].contains("# Memory") && turns[2].contains("current lessons"));
    assert!(turns[3].contains("pinned skill body"));
    assert!(turns[4].contains("the question"));
    let encoded = turns.join("\n");
    assert!(!encoded.contains("old lessons"));
    assert_eq!(encoded.matches("# Memory").count(), 1);

    // An empty latest snapshot takes the turn away.
    events.push(memory_event(7, run, None));
    let history = assemble_model_context(&events, &store, &binding, "system")
        .unwrap()
        .history;
    let encoded = turn_texts(&history).join("\n");
    assert!(!encoded.contains("# Memory"), "{encoded}");
}

/// A checkpoint an earlier build wrote pins the latest memory snapshot,
/// `AGENTS.md`, and every skill before it; one that composed the context
/// afresh recorded `AGENTS.md` and memory again just before itself. One this
/// build writes records `AGENTS.md` again, carries no skill, and leaves memory
/// to its summary (forever sessions spec, section 5.2; memory spec, section
/// 7.3).
#[test]
fn compaction_pins_memory_only_under_a_checkpoint_whose_summary_left_it_out() {
    let directory = tempfile::tempdir().expect("tempdir");
    let store =
        crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).expect("store");
    let binding = binding();
    let run = RunId::new_v7();
    let mut events = vec![
        agent_md_event(1, run, "workspace rules"),
        memory_event(2, run, Some("pinned lessons")),
        skill_loaded_event(3, run, "pinned skill body"),
    ];
    events.extend(user_events(4, run, "summarized user"));
    events.extend(user_events(6, run, "tail user"));
    let turns_of = |events: &[StoredEvent]| {
        turn_texts(
            &assemble_model_context(events, &store, &binding, "system")
                .unwrap()
                .history,
        )
    };
    let checkpoint = |seq, context_fresh, memory_in_summary| {
        event(
            seq,
            run,
            EventPayload::ContextCheckpointCommitted {
                commit: ContextCheckpointCommit {
                    context_fresh,
                    memory_in_summary,
                    ..summary_commit("summary", 1, 7, Some(6), None)
                },
            },
        )
    };

    let mut older = events.clone();
    older.push(checkpoint(8, false, false));
    let turns = turns_of(&older);
    assert!(turns[1].contains("workspace rules"), "{turns:?}");
    assert!(turns[2].contains("pinned lessons"));
    assert!(turns[3].contains("pinned skill body"));
    assert!(turns[4].contains("<summary>\\nsummary"));
    assert!(turns[5].contains("tail user"));
    assert!(!turns.join("\n").contains("summarized user"));

    let mut older_fresh = events.clone();
    older_fresh.push(agent_md_event(8, run, "workspace rules"));
    older_fresh.push(memory_event(9, run, Some("lessons read again")));
    older_fresh.push(checkpoint(10, true, false));
    let turns = turns_of(&older_fresh);
    assert!(turns[1].contains("workspace rules"), "{turns:?}");
    assert!(turns[2].contains("lessons read again"));
    assert!(turns[3].contains("<summary>\\nsummary"));
    assert!(!turns.join("\n").contains("pinned lessons"));

    let projected = project_summary_context(
        &events,
        &store,
        &binding,
        "system",
        7,
        Some(6),
        ("summary", SummaryFrame::Compaction),
        None,
    )
    .expect("projection");
    let turns = turn_texts(&projected.history);
    assert!(turns[1].contains("workspace rules"), "{turns:?}");
    assert!(turns[2].contains("<summary>\\nsummary"));
    assert!(turns[3].contains("tail user"));
    let joined = turns.join("\n");
    assert!(!joined.contains("pinned lessons"), "{turns:?}");
    assert!(!joined.contains("pinned skill body"));
    assert!(!joined.contains("summarized user"));

    // A native checkpoint keeps `AGENTS.md` before the conversation; its
    // window carries the memory, as a summary does.
    let history = assemble_model_context(&events, &store, &binding, "system")
        .unwrap()
        .history;
    assert!(turn_texts(&history)[2].contains("pinned lessons"));
    let retained = checkpoint_retained_history(&history, &events, None, None);
    let retained = turn_texts(&retained);
    assert_eq!(retained.len(), 2, "{retained:?}");
    assert!(!retained.join("\n").contains("pinned lessons"));

    events.push(agent_md_event(8, run, "workspace rules"));
    events.push(checkpoint(9, true, true));
    let replayed = assemble_model_context(&events, &store, &binding, "system").unwrap();
    assert_eq!(projected.history, replayed.history);
    assert_eq!(replayed.pinned_turns, 2);

    // A snapshot taken after it sits before the conversation again.
    events.push(memory_event(10, run, Some("later lessons")));
    let turns = turns_of(&events);
    assert!(turns[1].contains("workspace rules"), "{turns:?}");
    assert!(turns[2].contains("later lessons"));
    assert!(turns[3].contains("<summary>\\nsummary"));
    assert!(!turns.join("\n").contains("pinned lessons"));
}

/// A Responses binding with native compaction, and a window it compacted.
fn native_binding_and_window(
    binding: FrozenModelBinding,
) -> (
    FrozenModelBinding,
    cookie_agent_protocol::NativeContextWindow,
) {
    let mut binding = binding;
    binding.descriptor.capabilities.compaction = oven_sdk::CompactionCapability::Native;
    let sdk_window = OvenNativeContextWindow::new(
        AdapterId::new(binding.descriptor.adapter_id.as_str()),
        OvenNativeContextScope::new(
            oven_sdk::ProviderId::new(binding.selection.model.provider_id().as_str()),
            oven_sdk::ModelId::new(binding.selection.model.model_id().as_str()),
            ResourceId::new("selection-window").expect("resource"),
        )
        .expect("scope"),
        serde_json::json!({"type": "compaction", "id": "cmp_selection"}),
    )
    .expect("SDK window");
    let window = super::persist_native_context(sdk_window, &binding).expect("persisted window");
    (binding, window)
}

/// A log whose checkpoint at seq 4 summarizes seqs 1 to 3, with `checkpoint`
/// in it, and a live input after it.
fn checkpointed_log(run: RunId, checkpoint: ContextCheckpoint) -> Vec<StoredEvent> {
    let limit = SummaryByteLimit::new(1024).expect("limit");
    vec![
        event(
            1,
            run,
            EventPayload::UserInputSubmitted {
                content: "covered input".into(),
                client_input_id: None,
            },
        ),
        event(2, run, EventPayload::UserInputApplied { user_input_seq: 1 }),
        event(
            3,
            run,
            EventPayload::UserInputSubmitted {
                content: "covered follow-up".into(),
                client_input_id: None,
            },
        ),
        event(
            4,
            run,
            EventPayload::ContextCheckpointCommitted {
                commit: ContextCheckpointCommit {
                    reason: None,
                    context_fresh: false,
                    memory_in_summary: false,
                    checkpoint,
                    boundaries: ContextCheckpointBoundaries {
                        source_from_seq: 1,
                        source_through_seq: 3,
                        recent_from_seq: None,
                        input_through_seq: 3,
                        prior_checkpoint_seq: None,
                    },
                    budgets: ContextCheckpointBudgets {
                        context_limit_tokens: 100,
                        trigger_tokens: 70,
                        input_tokens_before: 60,
                        input_tokens_after: 5,
                        keep_recent_tokens: 0,
                        max_summary_bytes: limit,
                    },
                },
            },
        ),
        event(
            5,
            run,
            EventPayload::UserInputSubmitted {
                content: "live input".into(),
                client_input_id: None,
            },
        ),
        event(6, run, EventPayload::UserInputApplied { user_input_seq: 5 }),
    ]
}

fn summary_with_window(window: cookie_agent_protocol::NativeContextWindow) -> ContextCheckpoint {
    ContextCheckpoint::InternalSummary {
        checkpoint: InternalSummaryCheckpoint::new(
            "SUMMARY-TEXT".into(),
            InternalAgentInvocationId::new_v7(),
            InternalAgentRunId::new_v7(),
            SummaryByteLimit::new(1024).expect("limit"),
        )
        .expect("summary"),
        native: Some(cookie_agent_protocol::CheckpointNativeWindow {
            window,
            source_through_seq: 3,
        }),
        folded_tools: Vec::new(),
    }
}

/// `binding` as another provider's model of the same ID.
fn on_another_provider(binding: &FrozenModelBinding) -> FrozenModelBinding {
    let mut other = binding.clone();
    other.selection.model = format!("other.provider/{}", binding.selection.model.model_id())
        .parse()
        .expect("model key");
    other.descriptor = oven_sdk::LanguageModelDescriptor::new(
        oven_sdk::ModelIdentity::new(
            oven_sdk::ProviderId::new("other.provider"),
            oven_sdk::ModelId::new(binding.selection.model.model_id().as_str()),
        )
        .expect("identity"),
        binding.descriptor.adapter_id.clone(),
        binding.descriptor.capabilities.clone(),
    )
    .expect("descriptor");
    other
}

#[test]
fn a_window_serves_only_its_provider_and_model_and_the_summary_serves_the_rest() {
    let directory = tempfile::tempdir().expect("tempdir");
    let store =
        crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).expect("store");
    let (binding, window) = native_binding_and_window(crate::test_support::model_binding());
    let run = RunId::new_v7();
    let events = checkpointed_log(run, summary_with_window(window));
    let assemble = |binding: &FrozenModelBinding, use_windows: bool| {
        super::assemble_model_context_with(&events, &store, binding, "System prompt.", use_windows)
            .expect("context")
    };
    let uses_window = |context: &super::ModelContext| {
        let rendered = serde_json::to_string(&context.history).unwrap();
        assert!(rendered.contains("live input"));
        assert!(!rendered.contains("covered input"));
        match &context.native_context {
            Some(_) => {
                assert!(!rendered.contains("SUMMARY-TEXT"));
                true
            }
            None => {
                assert!(rendered.contains("SUMMARY-TEXT"));
                false
            }
        }
    };

    // The same provider and model: the window, whatever the variant.
    assert!(uses_window(&assemble(&binding, true)));
    let (variant, _) = native_binding_and_window(crate::test_support::variant_model_binding());
    assert_ne!(variant.selection.variant, binding.selection.variant);
    assert!(uses_window(&assemble(&variant, true)));
    // Another model on the provider, or another provider: the summary.
    let (other_model, _) =
        native_binding_and_window(crate::test_support::model_binding_named("fallback-one"));
    assert!(!uses_window(&assemble(&other_model, true)));
    assert!(!uses_window(&assemble(
        &on_another_provider(&binding),
        true
    )));
    // A provider that rejects windows: the summary.
    assert!(!uses_window(&assemble(&binding, false)));
}

#[test]
fn a_window_alone_that_cannot_serve_needs_a_summary_from_the_log() {
    let directory = tempfile::tempdir().expect("tempdir");
    let store =
        crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).expect("store");
    let (binding, window) = native_binding_and_window(crate::test_support::model_binding());
    let run = RunId::new_v7();
    let events = checkpointed_log(run, ContextCheckpoint::NativeWindow { window });
    let (other_model, _) =
        native_binding_and_window(crate::test_support::model_binding_named("fallback-one"));

    assert!(
        super::assemble_model_context_with(&events, &store, &binding, "System prompt.", true)
            .expect("its own model uses it")
            .native_context
            .is_some()
    );
    for (binding, use_windows) in [(&other_model, true), (&binding, false)] {
        assert!(matches!(
            super::assemble_model_context_with(
                &events,
                &store,
                binding,
                "System prompt.",
                use_windows
            ),
            Err(super::HistoryError::UnsummarizedNativeCheckpoint)
        ));
    }
    // The summary view reads the covered events from the log.
    let view = super::assemble_summary_view(&events, &store, &other_model, "System prompt.")
        .expect("summary view");
    let rendered = serde_json::to_string(&view.history).unwrap();
    assert!(rendered.contains("covered input"));
    assert!(rendered.contains("live input"));
    assert!(view.native_context.is_none());
}

/// What a best-effort read of a log keeps assembles into history: an
/// optional field it dropped and a required record it skipped leave no gap
/// the assembly trips over.
#[test]
fn history_assembles_from_a_best_effort_read() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let path = directory.path().join("events.jsonl");
    let session = SessionId(uuid::Uuid::from_u128(1));
    let run = RunId::new_v7();
    let binding = crate::test_support::model_binding();
    let agent =
        crate::test_support::agent_snapshot("test", cookie_agent_protocol::AgentMode::Primary);
    let mut creation = event(
        1,
        run,
        EventPayload::SessionCreated {
            delegation_ceiling: None,
            inherited_models: Vec::new(),
            cron: None,
            webhook: None,
            history_format: cookie_agent_protocol::HISTORY_FORMAT,
            short_id: "test_00000000".into(),
            origin: cookie_agent_protocol::SessionOrigin::Root,
            cwd_identity: cookie_agent_protocol::CwdIdentity::new("workspace:test").unwrap(),
            creation_selection: crate::test_support::run_selection("test"),
            revisions: run_started_revisions(&binding),
            creation_agent: Some(Box::new(agent)),
        },
    );
    creation.run_id = None;
    let mut optional = serde_json::to_value(event(
        2,
        run,
        EventPayload::DelegateChildTerminated {
            status: SessionStatus::Failed,
            reason: None,
        },
    ))
    .unwrap();
    optional["run_id"] = serde_json::Value::Null;
    optional["payload"]["reason"] = serde_json::json!(42);
    let mut broken_required = serde_json::to_value(event(
        3,
        run,
        EventPayload::run_finished(cookie_agent_protocol::RunOutcome::Failed {
            error: cookie_agent_protocol::SafeErrorMessage::new("failed").unwrap(),
            model_error: None,
            resolved_model: None,
        }),
    ))
    .unwrap();
    broken_required["payload"]["outcome"]["error"] = serde_json::json!(42);
    let lines = [
        serde_json::to_value(&creation).unwrap(),
        optional,
        broken_required,
    ]
    .iter()
    .map(|value| serde_json::to_string(value).unwrap() + "\n")
    .collect::<String>();
    std::fs::write(&path, lines).expect("write events");

    let log = crate::events::EventLog::open(path, session).expect("best-effort open");
    assert!(
        log.diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.skipped),
        "{:?}",
        log.diagnostics()
    );
    let artifacts = crate::ArtifactRouter::open_flat(directory.path().join("artifacts"))
        .expect("artifact store");
    assemble_full_history(&log.events(), &artifacts, &binding, "system")
        .expect("model history tolerates skipped records");
}

/// The revisions [`run_started_event`] records for `binding`.
fn run_started_revisions(binding: &FrozenModelBinding) -> cookie_agent_protocol::RuntimeRevisions {
    let EventPayload::RunStarted {
        revisions: Some(revisions),
        ..
    } = run_started_event(1, RunId::new_v7(), binding).payload
    else {
        unreachable!("run_started_event records revisions")
    };
    revisions
}

fn placed_agent_md_event(seq: u64, run: RunId, content: &str, in_place: bool) -> StoredEvent {
    event(
        seq,
        run,
        EventPayload::AgentMdLoaded {
            project: None,
            attachment: cookie_agent_protocol::AttachmentName::new(if in_place {
                "attached"
            } else {
                "local"
            })
            .unwrap(),
            entries: vec![AgentMdEntry {
                source: SafeDisplayText::new("/workspace/AGENTS.md").unwrap(),
                content: content.into(),
                byte_length: content.len() as u64,
            }],
            user: false,
            workspace: None,
            in_place,
        },
    )
}

fn skill_event(seq: u64, run: RunId, body: &str) -> StoredEvent {
    event(
        seq,
        run,
        EventPayload::SkillLoaded {
            name: format!("skill-{seq}"),
            rendered_body: body.into(),
            source_path: format!("/skill-{seq}/SKILL.md"),
            args: String::new(),
            base_dir: format!("/skill-{seq}"),
            supporting_files: Vec::new(),
        },
    )
}

/// Between refresh points, a skill and an attached machine's AGENTS.md sit
/// where they were loaded, so nothing before them moves; a refresh folds
/// the skill into the turns before the conversation and leaves the earlier
/// in-place AGENTS.md to the turn it composed (frozen context spec,
/// sections 6.3 and 6.4).
#[test]
fn in_place_context_sits_where_it_was_loaded_until_a_refresh() {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
    let run = RunId::new_v7();
    let mut events = vec![placed_agent_md_event(1, run, "top rules", false)];
    events.extend(user_events(2, run, "hello"));
    events.push(skill_event(4, run, "early skill"));
    events.push(placed_agent_md_event(5, run, "attached rules", true));
    let texts = |events: &[StoredEvent]| {
        assemble_model_context(events, &store, &binding(), "system")
            .unwrap()
            .history
            .iter()
            .map(|turn| serde_json::to_string(turn).unwrap())
            .collect::<Vec<_>>()
    };
    let before = texts(&events);
    assert_eq!(before.len(), 5, "{before:#?}");
    assert!(before[1].contains("top rules"));
    assert!(before[2].contains("hello"));
    assert!(before[3].contains("early skill"));
    assert!(before[4].contains("attached rules"));

    events.push(event(
        6,
        run,
        EventPayload::ContextRefreshed {
            reason: cookie_agent_protocol::RefreshReason::ToolsChanged,
            changed: Default::default(),
        },
    ));
    events.push(skill_event(7, run, "late skill"));
    let after = texts(&events);
    assert_eq!(after.len(), 5, "{after:#?}");
    assert!(after[1].contains("top rules"));
    assert!(after[2].contains("early skill"));
    assert!(after[3].contains("hello"));
    assert!(after[4].contains("late skill"));
    assert!(after.iter().all(|turn| !turn.contains("attached rules")));
}

mod forever;

/// A machine attached mid-session renders its `AGENTS.md` and memories where
/// they were recorded, until a checkpoint that composes the context afresh
/// reads both again from every attachment: then they are in the turns before
/// the conversation only, as after a refresh (frozen context spec, section
/// 6.1), though the checkpoint keeps the records in its tail.
#[test]
fn in_place_additions_fold_into_a_fresh_checkpoints_top_turns() {
    let directory = tempfile::tempdir().expect("tempdir");
    let store =
        crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).expect("store");
    let binding = binding();
    let run = RunId::new_v7();
    let machine_agent_md = |seq: u64, in_place: bool| {
        event(
            seq,
            run,
            EventPayload::AgentMdLoaded {
                project: None,
                attachment: cookie_agent_protocol::AttachmentName::new("lab").unwrap(),
                entries: vec![AgentMdEntry {
                    source: SafeDisplayText::new("/lab/AGENTS.md").unwrap(),
                    content: "lab machine rules".into(),
                    byte_length: 17,
                }],
                user: false,
                workspace: None,
                in_place,
            },
        )
    };
    let machine_memory = |seq: u64, in_place: bool| {
        event(
            seq,
            run,
            EventPayload::MemoryLoaded {
                snapshot: cookie_agent_protocol::MemorySnapshot {
                    machines: vec![cookie_agent_protocol::MemorySnapshotMachine {
                        machine: cookie_agent_protocol::MachineName::new("lab").unwrap(),
                        attachments: vec![
                            cookie_agent_protocol::AttachmentName::new("lab").unwrap(),
                        ],
                        memories: vec![cookie_agent_protocol::MemorySnapshotIndexEntry {
                            url: "machine://lab/gpu-quirks".into(),
                            description: "the lab gpu quirk".into(),
                            keywords: Vec::new(),
                            status: cookie_agent_protocol::MemoryDocumentStatus::default(),
                        }],
                        omitted: 0,
                    }],
                    // A whole snapshot, which a checkpoint takes, renders
                    // with the run's agent; one in place, for its machine only.
                    agent: (!in_place).then(|| cookie_agent_protocol::MemorySnapshotAgent {
                        agent: cookie_agent_protocol::AgentId::new("build").unwrap(),
                        memory: None,
                        omitted: false,
                        listed: None,
                    }),
                    ..cookie_agent_protocol::MemorySnapshot::default()
                },
                in_place,
            },
        )
    };
    let mut events = vec![agent_md_event(1, run, "workspace rules")];
    events.extend(user_events(2, run, "summarized user"));
    events.extend(user_events(4, run, "tail user"));
    events.push(machine_agent_md(6, true));
    events.push(machine_memory(7, true));
    events.extend(user_events(8, run, "after the attach"));
    let attached = events.clone();
    let count = |events: &[StoredEvent], text: &str| {
        let history = assemble_model_context(events, &store, &binding, "system")
            .unwrap()
            .history;
        turn_texts(&history).join("\n").matches(text).count()
    };
    assert_eq!(count(&events, "lab machine rules"), 1, "in place");
    assert_eq!(count(&events, "the lab gpu quirk"), 1, "in place");

    // The checkpoint keeps from the tail user on, and reads both again.
    events.push(agent_md_event(10, run, "workspace rules"));
    events.push(machine_agent_md(11, false));
    events.push(machine_memory(12, false));
    events.push(event(
        13,
        run,
        EventPayload::ContextCheckpointCommitted {
            commit: ContextCheckpointCommit {
                context_fresh: true,
                memory_in_summary: false,
                ..summary_commit("summary", 1, 9, Some(4), None)
            },
        },
    ));
    let history = assemble_model_context(&events, &store, &binding, "system")
        .unwrap()
        .history;
    let turns = turn_texts(&history);
    let encoded = turns.join("\n");
    assert_eq!(
        encoded.matches("lab machine rules").count(),
        1,
        "{turns:#?}"
    );
    assert_eq!(
        encoded.matches("the lab gpu quirk").count(),
        1,
        "{turns:#?}"
    );
    assert!(turns[1].contains("lab machine rules"), "{turns:#?}");
    assert!(encoded.contains("tail user") && encoded.contains("after the attach"));

    // One whose summary carries memory reads no memory again: the machine's
    // memories it kept stay where they were recorded.
    let mut events = attached;
    events.push(agent_md_event(10, run, "workspace rules"));
    events.push(machine_agent_md(11, false));
    events.push(event(
        12,
        run,
        EventPayload::ContextCheckpointCommitted {
            commit: ContextCheckpointCommit {
                context_fresh: true,
                memory_in_summary: true,
                ..summary_commit("summary", 1, 9, Some(4), None)
            },
        },
    ));
    let history = assemble_model_context(&events, &store, &binding, "system")
        .unwrap()
        .history;
    let turns = turn_texts(&history);
    let quirk = turns
        .iter()
        .position(|turn| turn.contains("the lab gpu quirk"))
        .expect("the machine's memories");
    let tail = turns
        .iter()
        .position(|turn| turn.contains("tail user"))
        .unwrap();
    assert!(tail < quirk, "{turns:#?}");
    assert_eq!(
        turns.join("\n").matches("the lab gpu quirk").count(),
        1,
        "{turns:#?}"
    );
}

fn scoped_agent_md_round(
    binding: &FrozenModelBinding,
    run: RunId,
    seq: u64,
    deliveries: Vec<cookie_agent_protocol::ScopedAgentMdDelivery>,
) -> Vec<StoredEvent> {
    let parts = (0..deliveries.len())
        .map(|index| PersistedAssistantPart::ToolCall {
            id: ModelCallId::new(format!("read-{seq}-{index}")).unwrap(),
            provider_item_id: None,
            name: SafeCode::new("read").unwrap(),
            input: serde_json::json!({"path":"src/main.rs"}),
            raw_input: None,
            metadata: None,
        })
        .collect();
    let mut events = vec![event(
        seq,
        run,
        EventPayload::ModelTurnCommitted {
            attempt_id: cookie_agent_protocol::AttemptId::new_v7(),
            model_turn_seq: seq,
            resolved_model: wire_model(binding),
            input_through_seq: seq - 1,
            turn: PersistedModelTurn {
                content: parts,
                provider_options: BTreeMap::new(),
                finish_reason: ModelFinishReason::ToolCalls,
                usage: Usage::default(),
                response_metadata: BTreeMap::new(),
                provider_metadata: BTreeMap::new(),
                native_replay: None,
            },
            warnings: Vec::new(),
            prefix_fingerprint: None,
        },
    )];
    for (index, delivery) in deliveries.into_iter().enumerate() {
        let call = ToolCallId::new_v7();
        let owner = AssistantToolCallRef {
            model_turn_seq: seq,
            content_index: index.try_into().unwrap(),
            model_call_id: ModelCallId::new(format!("read-{seq}-{index}")).unwrap(),
            provider_item_id: None,
        };
        for payload in [
            EventPayload::ToolCallStarted {
                start: ToolCallStart {
                    background: false,
                    output: Default::default(),
                    tool_call_id: call,
                    owner: owner.clone(),
                    presentation: crate::test_support::base_presentation(
                        PreparedPresentation::new(
                            SafeDisplayText::new("Read src/main.rs").unwrap(),
                            None,
                        ),
                    ),
                    operation_fingerprint: OperationFingerprint::from_prepared_operation(
                        &operation(),
                    ),
                },
            },
            EventPayload::ToolCallTerminated {
                termination: ToolCallTermination {
                    tool_call_id: call,
                    owner,
                    outcome: ToolTerminationOutcome::Completed,
                    result: Some(PersistedToolResult {
                        display: Vec::new(),
                        background: None,
                        retained_output: None,
                        title: SafeDisplayText::new("Read src/main.rs").unwrap(),
                        output: "file result".into(),
                        metadata: serde_json::json!({}),
                        attachments: Vec::new(),
                        additional_messages: Vec::new(),
                        loaded_tools: Vec::new(),
                    }),
                    error: None,
                    presentation: None,
                },
            },
            EventPayload::ScopedAgentMdLoaded {
                after_tool: call,
                delivery: Box::new(delivery),
            },
        ] {
            events.push(event(
                seq + u64::try_from(events.len()).unwrap(),
                run,
                payload,
            ));
        }
    }
    events
}

fn scoped_agent_md_file(
    attachment: &str,
    machine: &str,
    workspace: &str,
    body: &str,
) -> cookie_agent_protocol::ScopedAgentMdDelivery {
    use cookie_agent_protocol::{
        AgentMdWorkspace, AttachmentName, ScopedAgentMdDelivery, ScopedAgentMdSource,
    };
    ScopedAgentMdDelivery::full(
        ScopedAgentMdSource {
            attachment: AttachmentName::new(attachment).unwrap(),
            workspace: AgentMdWorkspace {
                machine: machine.into(),
                workspace: workspace.into(),
            },
            path: SafeDisplayText::new("src/AGENTS.md").unwrap(),
        },
        body.into(),
    )
    .unwrap()
}

#[test]
fn scoped_agent_md_replays_after_all_parallel_results_and_separates_scope_from_body() {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
    let binding = binding();
    let run = RunId::new_v7();
    let a = scoped_agent_md_file("one", "machine-a", "/root", "unique instructions\r\n");
    let mut b = scoped_agent_md_file("two", "machine-b", "/root", "unique instructions\r\n");
    b.content = None;
    let mut alias = scoped_agent_md_file("alias", "machine-b", "/root", "unique instructions\r\n");
    alias.content = None;
    let elsewhere = scoped_agent_md_file("two", "machine-b", "/elsewhere", "unique instructions\n");
    assert_ne!(a.sha256, elsewhere.sha256);
    let mut events = scoped_agent_md_round(&binding, run, 1, vec![a, b]);
    events.extend(scoped_agent_md_round(
        &binding,
        run,
        8,
        vec![alias, elsewhere],
    ));
    let history = assemble_full_history(&events, &store, &binding, "system").unwrap();
    let rounds: Vec<_> = history
        .windows(2)
        .filter_map(|pair| match pair {
            [HistoryTurn::Tool(results), reminder @ HistoryTurn::User(_)] => {
                Some((&results.results, serde_json::to_string(reminder).unwrap()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(rounds.len(), 2);
    assert_eq!(rounds[0].0.len(), 2);
    assert_eq!(rounds[0].1.matches("unique instructions").count(), 1);
    assert!(rounds[0].1.contains("machine-a"));
    assert!(rounds[0].1.contains("machine-b"));
    assert_eq!(rounds[1].1.matches("unique instructions").count(), 1);
    assert!(rounds[1].1.contains("/elsewhere"));
    assert!(!rounds[1].1.contains("alias"));
    oven_sdk::Request::new(history)
        .validate_for(&binding.descriptor.capabilities)
        .unwrap();
}

#[test]
fn scoped_agent_md_final_request_requires_original_reminder_and_retains_redelivery() {
    use oven_sdk::{HistoryTurn, InputPart};
    let directory = tempfile::tempdir().unwrap();
    let store = crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
    let binding = binding();
    let run = RunId::new_v7();
    let a = scoped_agent_md_file("one", "machine-a", "/root", "body retried after rewrite");
    let mut b = scoped_agent_md_file("two", "machine-b", "/root", "body retried after rewrite");
    b.content = None;
    let mut events = scoped_agent_md_round(&binding, run, 1, vec![a.clone()]);
    events.extend(scoped_agent_md_round(&binding, run, 5, vec![b.clone()]));
    let remove_first_full = |history: &mut Vec<HistoryTurn>| {
        let index = history.iter().position(|turn| {
            matches!(turn, HistoryTurn::User(message) if message.content.iter().any(|part| {
                matches!(part, InputPart::Text(text) if text.text.contains("body retried after rewrite"))
            }))
        }).unwrap();
        history.remove(index);
    };
    let mut context = assemble_model_context(&events, &store, &binding, "system").unwrap();
    remove_first_full(&mut context.history);
    let visible = context.scoped_instructions.in_request(&context.history);
    assert!(!visible.has_body(&a.sha256));
    assert!(!visible.contains(&b.source.workspace, &b.source.path));

    events.extend(scoped_agent_md_round(&binding, run, 9, vec![a.clone()]));
    let mut context = assemble_model_context(&events, &store, &binding, "system").unwrap();
    remove_first_full(&mut context.history);
    let visible = context.scoped_instructions.in_request(&context.history);
    assert!(visible.has_body(&a.sha256));
    assert!(visible.contains(&a.source.workspace, &a.source.path));
    assert!(!visible.contains(&b.source.workspace, &b.source.path));
}

#[test]
fn scoped_agent_md_is_not_replayed_to_acp_or_delegated_models() {
    use cookie_agent_protocol::{AgentId, InvocationId, SessionOrigin, acp_model_selection};
    let directory = tempfile::tempdir().unwrap();
    let store = crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
    let binding = binding();
    let run = RunId::new_v7();
    let file = scoped_agent_md_file("one", "machine-a", "/root", "native scoped body");
    let mut events = scoped_agent_md_round(&binding, run, 2, vec![file]);
    let assert_scope = |events: &[StoredEvent], binding, visible| {
        let text = turn_texts(&assemble_full_history(events, &store, binding, "system").unwrap())
            .join("\n");
        assert!(text.contains("file result"));
        assert_eq!(text.contains("native scoped body"), visible);
    };
    assert_scope(&events, &binding, true);
    let mut acp = binding.clone();
    acp.selection = acp_model_selection(&AgentId::new("test").unwrap());
    assert_scope(&events, &acp, false);

    let mut created = event(
        1,
        run,
        EventPayload::SessionCreated {
            delegation_ceiling: None,
            inherited_models: Vec::new(),
            cron: None,
            webhook: None,
            history_format: cookie_agent_protocol::HISTORY_FORMAT,
            short_id: "test_00000000".into(),
            origin: SessionOrigin::Delegated {
                root_session_id: SessionId::new_v7(),
                parent_session_id: SessionId::new_v7(),
                parent_run_id: RunId::new_v7(),
                parent_tool_call_id: ToolCallId::new_v7(),
                invocation_id: InvocationId::new_v7(),
                depth: 1,
            },
            cwd_identity: cookie_agent_protocol::CwdIdentity::new("workspace:test").unwrap(),
            creation_selection: crate::test_support::run_selection("test"),
            revisions: run_started_revisions(&binding),
            creation_agent: Some(Box::new(crate::test_support::agent_snapshot(
                "test",
                cookie_agent_protocol::AgentMode::Primary,
            ))),
        },
    );
    created.run_id = None;
    events.insert(0, created);
    assert_scope(&events, &binding, false);
}

#[test]
fn scoped_agent_md_does_not_resolve_references_to_cut_or_unanchored_bodies() {
    let directory = tempfile::tempdir().unwrap();
    let store = crate::ArtifactRouter::open_flat(directory.path().join("artifacts")).unwrap();
    let binding = binding();
    let run = RunId::new_v7();
    let old = scoped_agent_md_file("one", "machine-a", "/root", "verbatim scoped bytes");
    let mut reference = scoped_agent_md_file("two", "machine-b", "/root", "verbatim scoped bytes");
    reference.content = None;
    let old_round = scoped_agent_md_round(&binding, run, 1, vec![old.clone()]);
    let reference_round = scoped_agent_md_round(&binding, run, 6, vec![reference]);
    let assert_no_scopes = |events| {
        let history = assemble_model_context(events, &store, &binding, "system")
            .unwrap()
            .history;
        assert!(
            turn_texts(&history)
                .iter()
                .all(|turn| !turn.contains("src/AGENTS.md"))
        );
    };
    let mut orphaned = vec![old_round[3].clone()];
    orphaned.extend(reference_round.clone());
    assert_no_scopes(&orphaned);

    let mut events = old_round;
    events.push(event(
        5,
        run,
        EventPayload::ContextCheckpointCommitted {
            commit: summary_commit("previous activity", 1, 4, Some(1), None),
        },
    ));
    events.extend(reference_round);
    assert_no_scopes(&events);

    // Reconstructing from the same prefix after restart gives no visible body;
    // the first valid full delivery after the cut must show it again.
    events.extend(scoped_agent_md_round(
        &binding,
        RunId::new_v7(),
        10,
        vec![old],
    ));
    let history = assemble_model_context(&events, &store, &binding, "system")
        .unwrap()
        .history;
    assert_eq!(
        turn_texts(&history)
            .join("\n")
            .matches("verbatim scoped bytes")
            .count(),
        1
    );
}
