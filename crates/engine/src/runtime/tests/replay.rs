use cookie_agent_protocol::{EventPayload, VariantId};

use super::support::*;

#[tokio::test]
async fn no_auth_openai_chat_automatic_replay_persists_and_replays_after_restart() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let captured = tokio::spawn(async move {
        let mut requests = Vec::new();
        for _ in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            requests
                .push(String::from_utf8(read_scripted_http_request(&mut socket).await).unwrap());
            write_scripted_sse(&mut socket, "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"answer\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n").await;
        }
        requests
    });
    let primary = "---\ndescription: No-auth replay test\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions: {}\n---\nTest replay.\n";
    let capabilities = "input = [\"text\"]\noutput = [\"text\"]\ncontext_tokens = 4096\noutput_tokens = 1024\ntool_calling = true\nparallel_tool_calls = true\nstructured_output = false\nreasoning = false\ntemperature = true\ntop_p = true\nseed = false\nmedia = {}";
    let (mut fixture, selection) = custom_fixture_with_capabilities_and_variants(
        &endpoint,
        primary,
        None,
        None,
        false,
        None,
        None,
        4096,
        None,
        "openai-chat",
        Some(capabilities),
        Some("model_id = \"wire-noauth\""),
    );
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    run_replay_test_turn(&fixture, session.session_id, &selection, "first").await;
    fixture.engine.shutdown().await;
    fixture.engine = reopen_engine(&fixture);
    run_replay_test_turn(&fixture, session.session_id, &selection, "second").await;
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .unwrap()
        .log
        .events();
    let turns = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ModelTurnCommitted { turn, .. } => Some(turn),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(turns.len(), 2);
    for turn in turns {
        let artifact = turn.native_replay.as_ref().unwrap();
        assert_eq!(artifact.adapter_id().as_str(), "oven.openai.chat");
        assert_eq!(
            artifact.payload()["format"],
            "oven.openai.chat.assistant.v1"
        );
        assert_eq!(
            turn.provider_metadata["cookie_agent.replay_source_wire_model_id"],
            "wire-noauth"
        );
    }
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.payload, EventPayload::ModelReplayEvaluated { .. }))
    );

    let requests = tokio::time::timeout(std::time::Duration::from_secs(5), captured)
        .await
        .unwrap()
        .unwrap();
    for request in &requests {
        assert!(!request.to_ascii_lowercase().contains("authorization:"));
        assert_eq!(request_body(request)["model"], "wire-noauth");
    }
    assert!(
        request_body(&requests[1])["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["role"] == "assistant" && message["content"] == "answer")
    );
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn signed_tool_turn_replays_with_blank_text_after_commit_and_reopen() {
    use cookie_agent_protocol::PersistedAssistantPart;
    use serde_json::json;

    let thinking =
        anthropic_thinking_body(Some("signed")).replace(r#""text":"answer""#, r#""text":"\n\n""#);
    let (thinking, _) = thinking.split_once("event: message_delta").unwrap();
    let tool = anthropic_tool_body("toolu_blank", "list_runtimes", json!({}))
        .replace(r#""index":0"#, r#""index":2"#);
    let (_, tool) = tool.split_once("event: content_block_start").unwrap();
    let first = format!("{thinking}event: content_block_start{tool}");
    let (endpoint, captured, _, _) = scripted_server_with_delayed_response(
        vec![
            first,
            anthropic_usage_body("continued", 1, 0, 0),
            anthropic_usage_body("reopened", 1, 0, 0),
        ],
        usize::MAX,
    )
    .await;
    let (mut fixture, selection) = binding_fixture(&endpoint);
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    run_replay_test_turn(&fixture, session.session_id, &selection, "blank-tool-seed").await;
    fixture.engine.shutdown().await;
    fixture.engine = reopen_engine(&fixture);
    run_replay_test_turn(
        &fixture,
        session.session_id,
        &selection,
        "blank-tool-reopened",
    )
    .await;

    let projection = fixture.engine.inner.store.get(session.session_id).unwrap();
    let events = projection.log.events();
    assert_eq!(run_outcomes(&events), ["completed", "completed"]);
    let (seq, persisted) = events
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::ModelTurnCommitted {
                model_turn_seq,
                turn,
                ..
            } => Some((*model_turn_seq, turn)),
            _ => None,
        })
        .expect("reloaded turn");
    assert!(persisted.native_replay.is_some());
    assert!(matches!(persisted.content.as_slice(), [
        PersistedAssistantPart::Reasoning { .. },
        PersistedAssistantPart::Text { text, .. },
        PersistedAssistantPart::ToolCall { id, .. },
    ] if text == "\n\n" && id.as_str() == "toolu_blank"));
    assert!(events.iter().any(|event| matches!(&event.payload,
        EventPayload::ToolCallStarted { start } if start.owner.model_turn_seq == seq
            && start.owner.content_index == 2 && start.owner.model_call_id.as_str() == "toolu_blank"
    )));
    let requests = with_watchdog("blank text continuation and reopened replay", captured)
        .await
        .unwrap();
    let expected = json!([
        {"type": "thinking", "thinking": "reason", "signature": "signed"},
        {"type": "text", "text": "\n\n"},
        {"type": "tool_use", "id": "toolu_blank", "name": "list_runtimes", "input": {}},
    ]);
    for request in &requests[1..] {
        let body = request_body(request);
        assert!(
            body["messages"].as_array().unwrap().iter().any(|message| {
                message["role"] == "assistant" && message["content"] == expected
            }),
            "missing original native blocks: {}",
            body["messages"]
        );
    }
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn rejected_unsigned_replay_is_not_silently_removed_after_restart_or_variant_switch() {
    let (endpoint, captured) = anthropic_replay_server(vec![
        AnthropicReplayResponse::Thinking(None),
        AnthropicReplayResponse::Status400,
        AnthropicReplayResponse::Text("later run"),
    ])
    .await;
    let primary = "---\ndescription: Replay recovery test\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions: { memory: deny, cron: deny, webhook: deny, forward: deny }\n---\nReplay recovery.\n";
    let (mut fixture, selection) = custom_fixture_with_capabilities_and_variants(
        &endpoint,
        primary,
        None,
        None,
        false,
        None,
        None,
        4_096,
        None,
        "anthropic-compatible",
        Some(ANTHROPIC_REPLAY_CAPABILITIES),
        Some("variants = { recovery = { } }"),
    );
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    for id in ["unsigned-seed", "unsigned-recover"] {
        run_replay_test_turn(&fixture, session.session_id, &selection, id).await;
    }
    fixture.engine.shutdown().await;
    fixture.engine = reopen_engine(&fixture);
    let mut variant_selection = selection.clone();
    variant_selection.model.variant = Some(VariantId::new("recovery").unwrap());
    run_replay_test_turn(
        &fixture,
        session.session_id,
        &variant_selection,
        "unsigned-later-run",
    )
    .await;

    let requests = with_watchdog("captured fixture completion", captured)
        .await
        .expect("unsigned replay requests");
    assert_eq!(
        request_body(&requests[1])["messages"][1]["content"][0],
        serde_json::json!({"type":"thinking","thinking":"reason","signature":""})
    );
    assert_eq!(requests.len(), 3);
    assert!(anthropic_request_has_unsigned_thinking(&requests[2]));
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .unwrap()
        .log
        .events();
    assert_eq!(rejected_unsigned_replay_recovery_count(&events), 0);
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn signed_anthropic_replay_never_triggers_degradation() {
    let (endpoint, captured) = anthropic_replay_server(vec![
        AnthropicReplayResponse::Thinking(Some("signed")),
        AnthropicReplayResponse::Status400,
    ])
    .await;
    let primary = "---\ndescription: Signed replay test\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions: { memory: deny, cron: deny, webhook: deny, forward: deny }\n---\nSigned replay.\n";
    let (fixture, selection) = custom_fixture_with_capabilities(
        &endpoint,
        primary,
        None,
        None,
        false,
        None,
        None,
        4_096,
        None,
        "anthropic-compatible",
        Some(ANTHROPIC_REPLAY_CAPABILITIES),
    );
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    run_replay_test_turn(&fixture, session.session_id, &selection, "signed-seed").await;
    run_replay_test_turn(&fixture, session.session_id, &selection, "signed-reject").await;

    let requests = with_watchdog("captured fixture completion", captured)
        .await
        .expect("signed replay requests");
    assert_eq!(requests.len(), 2);
    assert_eq!(
        request_body(&requests[1])["messages"][1]["content"][0]["signature"],
        "signed"
    );
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .unwrap()
        .log
        .events();
    assert_eq!(rejected_unsigned_replay_recovery_count(&events), 0);
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn unsigned_replay_rejection_uses_normal_fallback_without_reasoning_removal() {
    let (endpoint, captured) = anthropic_replay_server(vec![
        AnthropicReplayResponse::Thinking(None),
        AnthropicReplayResponse::Status400,
        AnthropicReplayResponse::Text("variant fallback"),
    ])
    .await;
    let (fixture, selection) = anthropic_replay_fallback_fixture(&endpoint).await;
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    run_replay_test_turn(&fixture, session.session_id, &selection, "variant-seed").await;
    run_replay_test_turn(&fixture, session.session_id, &selection, "variant-reject").await;

    let requests = with_watchdog("captured fixture completion", captured)
        .await
        .expect("variant replay requests");
    assert_eq!(requests.len(), 3);
    assert!(anthropic_request_has_unsigned_thinking(&requests[1]));
    assert!(anthropic_request_has_unsigned_thinking(&requests[2]));
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .unwrap()
        .log
        .events();
    assert_eq!(rejected_unsigned_replay_recovery_count(&events), 0);
    assert!(events.iter().any(|event| matches!(
        event.payload,
        EventPayload::ModelFallback {
            attempts_on_from: 1,
            ..
        }
    )));
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn clean_tool_continuations_do_not_write_replay_audits() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let tool_call = |id: &str| {
        format!(
            "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"{id}\",\"type\":\"function\",\"function\":{{\"name\":\"missing\",\"arguments\":\"{{}}\"}}}}]}},\"finish_reason\":null}}]}}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n"
        )
    };
    let responses = [
        tool_call("call-1"),
        tool_call("call-2"),
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"answer\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".to_owned(),
    ];
    tokio::spawn(async move {
        for response in responses {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_scripted_http_request(&mut socket).await;
            write_scripted_sse(&mut socket, &response).await;
        }
    });
    let primary = "---\ndescription: Clean replay audit test\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions: {}\n---\nTest replay.\n";
    let capabilities = "input = [\"text\"]\noutput = [\"text\"]\ncontext_tokens = 4096\noutput_tokens = 1024\ntool_calling = true\nparallel_tool_calls = true\nstructured_output = false\nreasoning = false\ntemperature = true\ntop_p = true\nseed = false\nmedia = {}";
    let (mut fixture, selection) = custom_fixture_with_capabilities_and_variants(
        &endpoint,
        primary,
        None,
        None,
        false,
        None,
        None,
        4096,
        None,
        "openai-chat",
        Some(capabilities),
        None,
    );
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    run_replay_test_turn(&fixture, session.session_id, &selection, "only").await;

    fixture.engine.shutdown().await;
    fixture.engine = reopen_engine(&fixture);
    let projection = fixture.engine.inner.store.get(session.session_id).unwrap();
    assert!(projection.metadata().skipped_events.is_empty());
    let events = projection.log.events();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event.payload, EventPayload::ModelTurnCommitted { .. }))
            .count(),
        3
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.payload, EventPayload::ModelReplayEvaluated { .. }))
    );
}

/// Whether an Anthropic request replays any thinking block.
fn anthropic_request_has_thinking(request: &str) -> bool {
    request_body(request)["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .any(|block| block["type"] == "thinking" || block["type"] == "redacted_thinking")
}

fn signed_replay_primary() -> &'static str {
    "---\ndescription: Binding test\nmode: primary\nenabled: true\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions: { memory: deny, cron: deny, webhook: deny, forward: deny }\n---\nBinding.\n"
}

fn binding_fixture(endpoint: &str) -> (Fixture, cookie_agent_protocol::RunSelection) {
    custom_fixture_with_capabilities(
        endpoint,
        signed_replay_primary(),
        None,
        None,
        false,
        None,
        None,
        4_096,
        None,
        "anthropic-compatible",
        Some(ANTHROPIC_REPLAY_CAPABILITIES),
    )
}

fn run_outcomes(events: &[cookie_agent_protocol::StoredEvent]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::RunFinished {
                outcome: cookie_agent_protocol::Open::Known(outcome),
            } => Some(match outcome {
                cookie_agent_protocol::RunOutcome::Completed { .. } => "completed",
                cookie_agent_protocol::RunOutcome::Failed { .. } => "failed",
                cookie_agent_protocol::RunOutcome::Cancelled { .. } => "cancelled",
                cookie_agent_protocol::RunOutcome::Interrupted { .. } => "interrupted",
            }),
            _ => None,
        })
        .collect()
}

/// A replay the provider refuses as bound to a different conversation is
/// sent again at once without the earlier reasoning, and later requests
/// leave that reasoning out too (`docs/site/specs/thinking-replay-recovery.md`).
#[tokio::test]
async fn a_thinking_binding_mismatch_is_retried_once_without_the_earlier_reasoning() {
    let (endpoint, captured) = anthropic_replay_server(vec![
        AnthropicReplayResponse::Thinking(Some("signed")),
        AnthropicReplayResponse::BindingMismatch400,
        AnthropicReplayResponse::Thinking(Some("after-cut")),
        AnthropicReplayResponse::Text("later"),
    ])
    .await;
    let (fixture, selection) = binding_fixture(&endpoint);
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    run_replay_test_turn(&fixture, session.session_id, &selection, "seed").await;
    run_replay_test_turn(&fixture, session.session_id, &selection, "mismatch").await;
    run_replay_test_turn(&fixture, session.session_id, &selection, "later").await;

    let requests = with_watchdog("captured fixture completion", captured)
        .await
        .expect("binding requests");
    assert_eq!(requests.len(), 4);
    assert!(
        anthropic_request_has_thinking(&requests[1]),
        "the refused replay"
    );
    assert!(!anthropic_request_has_thinking(&requests[2]), "the retry");
    // The next turn leaves out the reasoning before the cut and replays the
    // reasoning made after it.
    let later = request_body(&requests[3]);
    let signatures = later["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .filter(|block| block["type"] == "thinking")
        .map(|block| block["signature"].as_str().unwrap_or_default().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(signatures, ["after-cut"]);

    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .unwrap()
        .log
        .events()
        .to_vec();
    assert_eq!(
        run_outcomes(&events),
        ["completed", "completed", "completed"]
    );
    // One cut, a refusal's, written before the attempt it recovers so a
    // client shows the cut instead of the failure; no diagnostic.
    let cuts = events
        .iter()
        .filter_map(|event| match event.payload {
            EventPayload::NativeReplayCut { cause, .. } => Some((event.seq, cause)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(cuts.len(), 1);
    assert_eq!(cuts[0].1, cookie_agent_protocol::ReplayCutCause::Refused);
    let abandoned = events
        .iter()
        .find(|event| matches!(event.payload, EventPayload::AttemptAbandoned { .. }))
        .unwrap();
    assert_eq!(abandoned.seq, cuts[0].0 + 1);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.payload, EventPayload::Diagnostic { .. }))
    );
    fixture.engine.shutdown().await;
}

fn prefix_binding_fixture(endpoint: &str) -> (Fixture, cookie_agent_protocol::RunSelection) {
    let capabilities = format!("{ANTHROPIC_REPLAY_CAPABILITIES}\nreasoning_binding = \"prefix\"");
    custom_fixture_with_capabilities(
        endpoint,
        signed_replay_primary(),
        None,
        None,
        false,
        None,
        None,
        4_096,
        None,
        "anthropic-compatible",
        Some(&capabilities),
    )
}

fn thinking_signatures(request: &str) -> Vec<String> {
    request_body(request)["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .filter(|block| block["type"] == "thinking")
        .map(|block| block["signature"].as_str().unwrap_or_default().to_owned())
        .collect()
}

fn cut_causes(
    events: &[cookie_agent_protocol::StoredEvent],
) -> Vec<cookie_agent_protocol::ReplayCutCause> {
    events
        .iter()
        .filter_map(|event| match event.payload {
            EventPayload::NativeReplayCut { cause, .. } => Some(cause),
            _ => None,
        })
        .collect()
}

/// On a model that binds its reasoning, reasoning whose prefix changed since
/// it was made is cut before the request, so the provider never refuses
/// it; reasoning in an unchanged prefix replays (frozen context spec,
/// section 4). Here a switch of agent preset refreshes the system prompt.
#[tokio::test]
async fn reasoning_whose_prefix_changed_is_cut_before_the_request() {
    let (endpoint, captured) = anthropic_replay_server(vec![
        AnthropicReplayResponse::Thinking(Some("first")),
        AnthropicReplayResponse::Thinking(Some("second")),
        AnthropicReplayResponse::Text("third"),
    ])
    .await;
    let (mut fixture, selection) = prefix_binding_fixture(&endpoint);
    fixture.engine.shutdown().await;
    let mut preset_agents = fixture.config.agents.clone();
    for agent in preset_agents.values_mut() {
        agent.body = "A preset's own prompt.\n".into();
    }
    fixture
        .config
        .agent_presets
        .insert("other".into(), preset_agents);
    fixture.engine = reopen_engine(&fixture);
    let preset = cookie_agent_protocol::RunSelection {
        preset: Some("other".into()),
        ..selection.clone()
    };
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    run_replay_test_turn(&fixture, session.session_id, &selection, "one").await;
    run_replay_test_turn(&fixture, session.session_id, &preset, "two").await;
    run_replay_test_turn(&fixture, session.session_id, &preset, "three").await;

    let requests = with_watchdog("captured fixture completion", captured)
        .await
        .expect("binding requests");
    assert_eq!(requests.len(), 3, "no request was refused");
    assert!(thinking_signatures(&requests[1]).is_empty());
    assert_eq!(thinking_signatures(&requests[2]), ["second"]);
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .unwrap()
        .log
        .events()
        .to_vec();
    assert_eq!(
        cut_causes(&events),
        [cookie_agent_protocol::ReplayCutCause::Refreshed]
    );
    let refreshes = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ContextRefreshed { reason, changed } => Some((*reason, changed.clone())),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(refreshes.len(), 1);
    assert_eq!(
        refreshes[0].0,
        cookie_agent_protocol::RefreshReason::AgentChanged
    );
    assert!(refreshes[0].1.system_prompt);
    assert!(
        events
            .iter()
            .all(|event| !matches!(event.payload, EventPayload::AttemptAbandoned { .. }))
    );
    assert!(events.iter().all(|event| !matches!(
        &event.payload,
        EventPayload::ModelTurnCommitted {
            prefix_fingerprint: None,
            ..
        }
    )));
    fixture.engine.shutdown().await;
}

/// An edited AGENTS.md waits for the next compaction or refresh, so the
/// prefix stays and the reasoning replays.
#[tokio::test]
async fn an_edited_agents_md_leaves_the_prefix_and_its_reasoning() {
    let (endpoint, captured) = anthropic_replay_server(vec![
        AnthropicReplayResponse::Thinking(Some("first")),
        AnthropicReplayResponse::Text("second"),
    ])
    .await;
    let (fixture, selection) = prefix_binding_fixture(&endpoint);
    let agents_md = fixture._directory.path().join("AGENTS.md");
    write_private_test_file(&agents_md, "rules, first version");
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    run_replay_test_turn(&fixture, session.session_id, &selection, "one").await;
    write_private_test_file(&agents_md, "rules, second version");
    run_replay_test_turn(&fixture, session.session_id, &selection, "two").await;
    let requests = with_watchdog("captured fixture completion", captured)
        .await
        .expect("binding requests");
    assert_eq!(thinking_signatures(&requests[1]), ["first"]);
    assert!(requests[1].contains("rules, first version"));
    assert!(!requests[1].contains("rules, second version"));
    fixture.engine.shutdown().await;
}

/// A model that does not bind records no fingerprints and never cuts before
/// a request.
#[tokio::test]
async fn a_model_that_does_not_bind_is_never_cut_before_a_request() {
    let (endpoint, captured) = anthropic_replay_server(vec![
        AnthropicReplayResponse::Thinking(Some("first")),
        AnthropicReplayResponse::Text("second"),
    ])
    .await;
    let (fixture, selection) = binding_fixture(&endpoint);
    let agents_md = fixture._directory.path().join("AGENTS.md");
    write_private_test_file(&agents_md, "rules, first version");
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    run_replay_test_turn(&fixture, session.session_id, &selection, "one").await;
    write_private_test_file(&agents_md, "rules, second version");
    run_replay_test_turn(&fixture, session.session_id, &selection, "two").await;
    let requests = with_watchdog("captured fixture completion", captured)
        .await
        .expect("binding requests");
    assert_eq!(thinking_signatures(&requests[1]), ["first"]);
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .unwrap()
        .log
        .events()
        .to_vec();
    assert!(cut_causes(&events).is_empty());
    assert!(events.iter().all(|event| !matches!(
        &event.payload,
        EventPayload::ModelTurnCommitted {
            prefix_fingerprint: Some(_),
            ..
        }
    )));
    fixture.engine.shutdown().await;
}

/// A block the provider reports dropping cuts every turn's reasoning so far,
/// the new turn's included; one it let through is reported as drift.
#[tokio::test]
async fn provider_reported_transformations_cut_or_report_drift() {
    let (endpoint, captured) = anthropic_replay_server(vec![
        AnthropicReplayResponse::Thinking(Some("first")),
        AnthropicReplayResponse::ThinkingTransformed("second", "thinking_dropped"),
        AnthropicReplayResponse::ThinkingTransformed("third", "thinking_mismatch_allowed"),
        AnthropicReplayResponse::Text("fourth"),
    ])
    .await;
    let (fixture, selection) = prefix_binding_fixture(&endpoint);
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    for input in ["one", "two", "three", "four"] {
        run_replay_test_turn(&fixture, session.session_id, &selection, input).await;
    }
    let requests = with_watchdog("captured fixture completion", captured)
        .await
        .expect("binding requests");
    assert_eq!(requests.len(), 4);
    assert_eq!(thinking_signatures(&requests[1]), ["first"]);
    assert!(thinking_signatures(&requests[2]).is_empty());
    assert_eq!(thinking_signatures(&requests[3]), ["third"]);
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .unwrap()
        .log
        .events()
        .to_vec();
    assert_eq!(
        cut_causes(&events),
        [cookie_agent_protocol::ReplayCutCause::ProviderDropped]
    );
    // The cut keeps what the provider said of the block, for the transcript.
    let dropped = events
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::NativeReplayCut { dropped, .. } => Some(dropped.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        dropped,
        [cookie_agent_protocol::DroppedReasoning {
            path: "messages.1.content.0".into(),
            reason: "prefix_binding_mismatch".into(),
        }]
    );
    let drift = events
        .iter()
        .filter(|event| matches!(&event.payload, EventPayload::Diagnostic { kind, .. } if kind.as_str() == "reasoning_prefix_drift"))
        .count();
    assert_eq!(drift, 1);
    fixture.engine.shutdown().await;
}

/// The one retry refused again fails the attempt as any refused request
/// does, with a single cut.
#[tokio::test]
async fn a_second_binding_mismatch_fails_the_attempt() {
    let (endpoint, captured) = anthropic_replay_server(vec![
        AnthropicReplayResponse::Thinking(Some("signed")),
        AnthropicReplayResponse::BindingMismatch400,
        AnthropicReplayResponse::BindingMismatch400,
    ])
    .await;
    let (fixture, selection) = binding_fixture(&endpoint);
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    run_replay_test_turn(&fixture, session.session_id, &selection, "seed").await;
    run_replay_test_turn(&fixture, session.session_id, &selection, "mismatch").await;
    let requests = with_watchdog("captured fixture completion", captured)
        .await
        .expect("binding requests");
    assert_eq!(requests.len(), 3);
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .unwrap()
        .log
        .events()
        .to_vec();
    assert_eq!(run_outcomes(&events), ["completed", "failed"]);
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event.payload, EventPayload::NativeReplayCut { .. }))
            .count(),
        1
    );
    fixture.engine.shutdown().await;
}

/// Another 400, such as a tampered signature, is not recovered.
#[tokio::test]
async fn a_tampered_signature_is_not_recovered() {
    let (endpoint, captured) = anthropic_replay_server(vec![
        AnthropicReplayResponse::Thinking(Some("signed")),
        AnthropicReplayResponse::Status400,
    ])
    .await;
    let (fixture, selection) = binding_fixture(&endpoint);
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    run_replay_test_turn(&fixture, session.session_id, &selection, "seed").await;
    run_replay_test_turn(&fixture, session.session_id, &selection, "tampered").await;
    let requests = with_watchdog("captured fixture completion", captured)
        .await
        .expect("binding requests");
    assert_eq!(requests.len(), 2);
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .unwrap()
        .log
        .events()
        .to_vec();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.payload, EventPayload::NativeReplayCut { .. }))
    );
    fixture.engine.shutdown().await;
}

/// A revert to before a cut removes it: the reasoning before it replays
/// again.
#[tokio::test]
async fn a_revert_to_before_a_cut_replays_the_earlier_reasoning_again() {
    let (endpoint, captured) = anthropic_replay_server(vec![
        AnthropicReplayResponse::Thinking(Some("signed")),
        AnthropicReplayResponse::BindingMismatch400,
        AnthropicReplayResponse::Text("recovered"),
        AnthropicReplayResponse::Text("after revert"),
    ])
    .await;
    let (fixture, selection) = binding_fixture(&endpoint);
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    run_replay_test_turn(&fixture, session.session_id, &selection, "seed").await;
    let seed_end = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .unwrap()
        .log
        .events()
        .last()
        .unwrap()
        .seq;
    run_replay_test_turn(&fixture, session.session_id, &selection, "mismatch").await;
    let last = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .unwrap()
        .log
        .events()
        .last()
        .unwrap()
        .seq;
    fixture
        .engine
        .revert_session(
            session.session_id,
            seed_end,
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
            Some(last),
        )
        .await
        .expect("revert to before the cut");
    run_replay_test_turn(&fixture, session.session_id, &selection, "again").await;
    let requests = with_watchdog("captured fixture completion", captured)
        .await
        .expect("binding requests");
    assert_eq!(requests.len(), 4);
    assert!(anthropic_request_has_thinking(&requests[3]));
    fixture.engine.shutdown().await;
}

/// A compaction whose summary request the provider refuses for a stale
/// thinking binding is tried once more without the reasoning, and commits.
#[tokio::test]
async fn a_compaction_refused_for_a_thinking_binding_retries_without_reasoning() {
    let (endpoint, captured) = anthropic_replay_server(vec![
        AnthropicReplayResponse::Thinking(Some("signed")),
        AnthropicReplayResponse::Text("second answer"),
        AnthropicReplayResponse::BindingMismatch400,
        AnthropicReplayResponse::Text("the summary"),
    ])
    .await;
    let (fixture, selection) = binding_fixture(&endpoint);
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    run_replay_test_turn(&fixture, session.session_id, &selection, "seed").await;
    run_replay_test_turn(&fixture, session.session_id, &selection, "second").await;
    assert!(
        fixture
            .engine
            .compact_session(
                session.session_id,
                None,
                cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
            )
            .await
            .expect("compaction")
    );
    let requests = with_watchdog("captured fixture completion", captured)
        .await
        .expect("compaction requests");
    assert_eq!(requests.len(), 4);
    assert!(
        anthropic_request_has_thinking(&requests[2]),
        "the refused summary request"
    );
    assert!(!anthropic_request_has_thinking(&requests[3]), "the retry");
    let events = fixture
        .engine
        .inner
        .store
        .get(session.session_id)
        .unwrap()
        .log
        .events()
        .to_vec();
    assert!(events.iter().any(|event| matches!(&event.payload, EventPayload::ContextCheckpointCommitted { commit }
        if matches!(&commit.checkpoint, cookie_agent_protocol::ContextCheckpoint::InternalSummary { checkpoint, .. } if checkpoint.summary() == "the summary"))));
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn responses_model_switch_after_a_cancelled_tool_turn_sends_no_private_state() {
    use std::sync::Arc;

    use cookie_agent_protocol::{
        ClientRunId, EventOrigin, InputDelivery, PermissionMode, RunStartParams,
        SessionSubmitInputParams, SessionSubmitInputResult,
    };
    use serde_json::json;

    let reasoning = json!({"type": "reasoning", "id": "rs_tool", "summary": [],
        "encrypted_content": "opaque-tool-state"});
    let call = json!({"type": "function_call", "id": "fc_write", "status": "completed",
        "call_id": "call_write", "name": "write", "arguments": "{}"});
    let first = responses_metadata_sse(vec![
        json!({"type": "response.output_item.done", "output_index": 0, "item": reasoning}),
        json!({"type": "response.output_item.done", "output_index": 1, "item": call}),
        json!({"type": "response.completed", "response": {
            "id": "resp_encrypted_tool", "model": "group/fallback", "status": "completed",
            "output": [reasoning, call],
        }}),
    ]);
    let (endpoint, requests) = responses_route_server(
        vec![],
        vec![(200, first), responses_text_stream("answer on the target")],
    )
    .await;
    let (fixture, target) = custom_fixture_with_capabilities(
        &endpoint,
        "---\ndescription: Responses model switch test\nmode: primary\nenabled: true\nmodels:\n  - { model: \"custom.test/group/model\", variant: base }\n  - { model: \"custom.test/group/fallback\", variant: base }\npermissions: { write: ask }\n---\nTest switching Responses models.\n",
        None,
        None,
        false,
        None,
        None,
        8192,
        None,
        "openai-responses",
        Some(&RESPONSES_REPLAY_CAPABILITIES.replace("reasoning = false", "reasoning = true")),
    );
    let engine = &fixture.engine;
    let executed = Arc::new(TestFlag::default());
    engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestWriteProvider {
            executed: Arc::clone(&executed),
        }),
    );
    let mut source = target.clone();
    source.model.model = "custom.test/group/fallback".parse().unwrap();
    let session = engine.create_session(source.clone()).unwrap().session_id;
    let origin = EventOrigin::new("client:test").unwrap();
    engine
        .set_permission_mode(session, PermissionMode::Ask, origin.clone())
        .await
        .unwrap();
    let source_run = engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session,
                client_run_id: ClientRunId::new("source").unwrap(),
                selection: source,
                content: "source input".into(),
            },
            origin.clone(),
        )
        .await
        .unwrap()
        .run_id;
    wait_for_escalated_approval(engine, session).await;
    engine.cancel_run(source_run, origin.clone()).await.unwrap();
    wait_for_session_not_running(engine, session).await;
    wait_for_run_inactive(engine, source_run).await;
    assert!(!executed.is_set());

    // The target's configured fallback is the original model: the switched
    // run must be served by the target itself, not by falling back to it.
    assert!(
        engine
            .select_model(session, target, origin.clone())
            .await
            .unwrap()
    );
    let SessionSubmitInputResult::Started { run_id } = engine
        .submit_input(
            SessionSubmitInputParams {
                session,
                client_run_id: ClientRunId::new("target").unwrap(),
                content: "continue with the new model".into(),
                mode: InputDelivery::Queue,
                selection: None,
                reset_fallback: false,
            },
            origin,
        )
        .await
        .unwrap()
    else {
        panic!("the previous run is no longer active");
    };
    wait_for_session_not_running(engine, session).await;
    let events = engine.inner.store.log(session).unwrap().events();
    let requests = requests.lock().unwrap().clone();
    assert_eq!(run_outcomes(&events), ["cancelled", "completed"]);
    assert!(!executed.is_set(), "the switch executed the cancelled call");
    assert!(!events.iter().any(|event| event.run_id == Some(run_id)
        && matches!(event.payload, EventPayload::ModelFallback { .. })));
    let [_, (_, body)] = requests.as_slice() else {
        panic!("expected the source request and one switched request: {requests:?}")
    };
    assert!(
        !body.contains("opaque-tool-state"),
        "foreign reasoning: {body}"
    );
    let body: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(body["model"], "group/model");
    let input = body["input"].as_array().unwrap();
    assert!(input.iter().all(|item| item["type"] != "reasoning"));
    let call = input
        .iter()
        .find(|item| item["type"] == "function_call")
        .expect("the cancelled call stays in history");
    assert_eq!(call["call_id"], "call_write");
    assert!(call.get("id").is_none(), "foreign function item ID: {call}");
    assert!(
        input
            .iter()
            .any(|item| item["type"] == "function_call_output" && item["call_id"] == "call_write")
    );
    engine.shutdown().await;
}
