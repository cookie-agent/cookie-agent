use std::sync::{Arc, atomic::Ordering};

use cookie_agent_protocol::{
    AgentId, ClientRunId, EventOrigin, EventPayload, ModelSelection, Open, ReplayDisposition,
    RunId, RunOutcome, RunSelection, RunStartParams, SessionId, ToolTerminationOutcome,
};
use serde_json::{Value, json};

use super::support::*;
use crate::Engine;

const ASTRA_62: &str = "gpt-6.2-astra";
const ASTRA_63: &str = "gpt-6.3-astra";
const REASONING_ID: &str = "rs_switch_fixture";
const ENCRYPTED: &str = "mock-encrypted-for-astra-6.2";
const ITEM_ID: &str = "fc_switch_fixture";
const CALL_ID: &str = "call_switch_fixture";
const TOOL: &str = "parallel_read";
const ARGUMENTS: &str = r#"{"name":"replay fixture"}"#;

fn astra_fixture(endpoint: &str) -> Fixture {
    // Astra 6.2 really is a fallback for 6.3. A successful run by itself
    // would not prove that the switched-to model was reached.
    let primary = format!(
        "---\ndescription: Responses switch replay\nmode: primary\nmodels: [custom.astra/{ASTRA_63}, custom.astra/{ASTRA_62}]\npermissions: {{ read: allow }}\n---\nTest replay.\n"
    );
    let capabilities = "input = [\"text\"], output = [\"text\"], context_tokens = 32768, output_tokens = 1024, tool_calling = true, parallel_tool_calls = true, structured_output = false, reasoning = true, temperature = false, top_p = false, seed = false, native_replay = \"optional\", compaction = \"unsupported\", media = {}";
    let config = format!(
        r#"
[session_title]
generate_on_first_turn = false

[providers."custom.astra"]
source = "custom"
endpoint = "{endpoint}"
adaptor = "openai-responses"
auth = {{ method = "bearer-api-key-v1", values = {{ api_key = "fixture-key" }} }}

[providers."custom.astra".models."{ASTRA_62}"]
display_name = "Astra 6.2 fixture"
capabilities = {{ {capabilities} }}

[providers."custom.astra".models."{ASTRA_63}"]
display_name = "Astra 6.3 fixture"
capabilities = {{ {capabilities} }}
"#
    );
    synthetic_default_fixture_with_config(Some(&primary), endpoint, &config)
        .expect("Responses switch fixture")
}

fn selection(model: &str) -> RunSelection {
    RunSelection {
        agent: AgentId::new("primary").unwrap(),
        model: ModelSelection {
            model: format!("custom.astra/{model}").parse().unwrap(),
            variant: None,
        },
        preset: None,
        acp_runtime: None,
    }
}

fn encrypted_tool_stream() -> (u16, String) {
    let reasoning = json!({
        "type": "reasoning", "id": REASONING_ID, "encrypted_content": ENCRYPTED,
        "summary": [{"type": "summary_text", "text": "Use the fixture tool."}],
    });
    let call = json!({
        "type": "function_call", "id": ITEM_ID, "call_id": CALL_ID,
        "name": TOOL, "arguments": ARGUMENTS,
    });
    (
        200,
        responses_metadata_sse(vec![
            json!({"type": "response.output_item.done", "output_index": 0, "item": reasoning}),
            json!({"type": "response.output_item.done", "output_index": 1, "item": call}),
            json!({"type": "response.completed", "response": {
                "id": "resp_switch_fixture", "status": "completed", "output": [reasoning, call],
                "usage": {"input_tokens": 1, "output_tokens": 1},
            }}),
        ]),
    )
}

async fn run_turn(
    engine: &Engine,
    session: SessionId,
    selection: RunSelection,
    input: &str,
) -> RunId {
    let run = start_run_when_idle(
        engine,
        RunStartParams {
            reset_fallback: false,
            session,
            client_run_id: ClientRunId::new(input).unwrap(),
            selection,
            content: input.into(),
        },
        EventOrigin::new("client:test").unwrap(),
    )
    .await
    .expect("started run")
    .run_id;
    let event = await_event(engine, session, "switch replay run finished", |event| {
        event.run_id == Some(run) && matches!(event.payload, EventPayload::RunFinished { .. })
    })
    .await;
    assert!(
        matches!(
            event.payload,
            EventPayload::RunFinished {
                outcome: Open::Known(RunOutcome::Completed { .. }),
            }
        ),
        "{input}: {:?}",
        event.payload
    );
    run
}

#[tokio::test]
async fn responses_astra_switch_replays_completed_tool_without_fallback() {
    let (endpoint, requests) = responses_route_server(
        vec![],
        vec![
            encrypted_tool_stream(),
            responses_text_stream("seed complete"),
            responses_text_stream("answer after switch"),
            responses_text_stream("answer back on source"),
        ],
    )
    .await;
    let fixture = astra_fixture(&endpoint);
    let engine = &fixture.engine;
    let state = Arc::new(ParallelToolState::default());
    engine.register_tool_provider(
        crate::ToolLayer::Local,
        Arc::new(TestParallelToolProvider {
            state: Arc::clone(&state),
            barrier: None,
        }),
    );
    let source = selection(ASTRA_62);
    let session = engine.create_session(source.clone()).unwrap().session_id;
    run_turn(engine, session, source.clone(), "seed").await;
    assert_eq!(state.started.load(Ordering::SeqCst), 1);
    let target = selection(ASTRA_63);
    let switched_run = run_turn(engine, session, target.clone(), "switch").await;
    run_turn(engine, session, source.clone(), "switch-back").await;
    assert_eq!(
        state.started.load(Ordering::SeqCst),
        1,
        "replay executed the tool again"
    );

    let events = engine.inner.store.get(session).unwrap().log.events();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.payload, EventPayload::ModelFallback { .. }))
    );
    // Preflight must audit the discard even though the adapter never sees
    // the foreign artifact. Several prior turns can contribute decisions;
    // the client coalesces their notices.
    let mut decisions = events
        .iter()
        .filter(|event| event.run_id == Some(switched_run))
        .filter_map(|event| match &event.payload {
            EventPayload::ModelReplayEvaluated {
                resolved_model,
                ordered_decisions,
                ..
            } if resolved_model.selection == target.model => Some(ordered_decisions),
            _ => None,
        })
        .flatten();
    assert!(
        decisions.any(|decision| matches!(&decision.disposition,
            ReplayDisposition::DiscardedForeignModelSelection { found, expected }
                if found == &source.model && expected == &target.model
        )),
        "the Astra 6.3 run must audit the preflight discard of Astra 6.2 replay"
    );
    let (seq, artifact) = events
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::ModelTurnCommitted {
                model_turn_seq,
                turn,
                ..
            } => Some((
                *model_turn_seq,
                turn.native_replay.as_ref().expect("recorded native replay"),
            )),
            _ => None,
        })
        .expect("seed model turn");
    assert_eq!(
        artifact.payload()["items"][0]["encrypted_content"],
        ENCRYPTED
    );
    let starts: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ToolCallStarted { start } => Some(start),
            _ => None,
        })
        .collect();
    let [start] = starts.as_slice() else {
        panic!("expected one tool start: {starts:?}")
    };
    assert_eq!(start.owner.model_turn_seq, seq);
    assert_eq!(start.owner.model_call_id.as_str(), CALL_ID);
    assert_eq!(
        start.owner.provider_item_id.as_ref().unwrap().as_str(),
        ITEM_ID
    );
    let terminations: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ToolCallTerminated { termination } => Some(termination),
            _ => None,
        })
        .collect();
    let [termination] = terminations.as_slice() else {
        panic!("expected one tool termination: {terminations:?}")
    };
    assert_eq!(termination.owner, start.owner);
    assert_eq!(termination.tool_call_id, start.tool_call_id);
    assert_eq!(termination.outcome, ToolTerminationOutcome::Completed);
    let result = termination.result.as_ref().expect("recorded tool result");
    assert_eq!(result.output, "replay fixture completed");

    let requests = requests.lock().expect("captured requests").clone();
    assert_eq!(
        requests.len(),
        4,
        "expected only the seed, tool continuation, switch, and switch back"
    );
    for (index, ((route, body), expected_model)) in requests
        .iter()
        .zip([ASTRA_62, ASTRA_62, ASTRA_63, ASTRA_62])
        .enumerate()
    {
        assert_eq!(route, "POST /v1/responses HTTP/1.1");
        let body: Value = serde_json::from_str(body).expect("Responses request body");
        assert_eq!(body["model"], expected_model, "request {index}");
        if index == 0 {
            continue; // The seed request precedes the tool call and result.
        }
        let input = body["input"].as_array().expect("Responses input items");
        let pair: Vec<_> = input
            .iter()
            .filter(|item| {
                matches!(
                    item["type"].as_str(),
                    Some("function_call" | "function_call_output")
                )
            })
            .collect();
        let [call, output] = pair.as_slice() else {
            panic!("expected exactly one call/result pair in request {index}: {input:?}")
        };
        assert_eq!(call["type"], "function_call");
        assert_eq!(call["call_id"], CALL_ID);
        assert_eq!(call["name"], TOOL);
        assert_eq!(
            serde_json::from_str::<Value>(call["arguments"].as_str().unwrap()).unwrap(),
            json!({"name": "replay fixture"})
        );
        assert_eq!(output["type"], "function_call_output");
        assert_eq!(output["call_id"], CALL_ID);
        let output: Value = serde_json::from_str(output["output"].as_str().unwrap()).unwrap();
        assert_eq!(
            output,
            json!([
                {"type": "text", "value": result.output},
                {"type": "json", "value": {"title": result.title, "metadata": result.metadata}},
            ])
        );

        if expected_model == ASTRA_63 {
            assert!(call.get("id").is_none(), "foreign function item ID: {call}");
            assert!(
                input.iter().all(|item| item["type"] != "reasoning"),
                "foreign reasoning: {input:?}"
            );
            assert!(
                input.iter().any(|item| item["role"] == "assistant"
                    && item["content"][0]["text"] == "seed complete")
            );
        } else {
            // In the live continuation and after switching back, the source's
            // private replay still goes out on its own wire model.
            assert_eq!(call["id"], ITEM_ID);
            assert!(input.iter().any(|item| item["type"] == "reasoning"
                && item["id"] == REASONING_ID
                && item["encrypted_content"] == ENCRYPTED));
        }
    }
    engine.shutdown().await;
}
