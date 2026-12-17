//! `delegate_subagent`'s `model` and `effort` for an ACP agent
//! (`docs/site/specs/delegate-model-effort.md` sections 4.2 and 5.4): its
//! own model and effort values, set when its session starts.

use super::super::acp_input::options_set;
use super::*;

const DOCUMENT: &str = "---\ndescription: Fixture that delegates\nmode: all\nacp: {}\npermissions:\n  subagent: { fixture: allow }\n---\n";

/// What the fixture agent's child session answered when `arguments` (added
/// to a fixed task) delegated to it, and the `(option, value)` pairs it was
/// sent over the whole run.
async fn delegate_to_fixture(arguments: serde_json::Value) -> (String, Vec<(String, String)>) {
    let acp = acp_fixture(&[], &[("fixture.md", DOCUMENT)]).await;
    let engine = acp.engine();
    let session = engine.create_session(selection()).unwrap().session_id;
    // The parent's own start teaches cookie the agent's options.
    turn(engine, session, "first", "say hello").await;
    let before = options_set(&acp).len();
    let mut call = serde_json::json!({
        "description": "Child turn",
        "prompt": "say from the child",
        "agent": "fixture",
    });
    call.as_object_mut()
        .unwrap()
        .extend(arguments.as_object().unwrap().clone());
    let outcome = turn(
        engine,
        session,
        "delegate",
        &format!("mcp call delegate_subagent {call}"),
    )
    .await;
    (final_text(&outcome), options_set(&acp).split_off(before))
}

#[tokio::test(flavor = "multi_thread")]
async fn an_acp_child_takes_its_agents_own_model_and_an_effort_over_its_levels() {
    let (text, set) =
        delegate_to_fixture(serde_json::json!({"model": "large", "effort": 100})).await;
    assert_eq!(
        set,
        [
            ("mode".to_owned(), "auto".to_owned()),
            ("model".to_owned(), "large".to_owned()),
            ("reasoning_effort".to_owned(), "high".to_owned()),
        ]
    );
    // The result opens with what the agent ran on.
    assert!(
        text.contains("started on model `large`, effort 100: high of low, high"),
        "{text}"
    );
    assert!(text.contains("from the child"), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_negative_effort_leaves_the_agents_effort_alone() {
    let (_, set) = delegate_to_fixture(serde_json::json!({"model": "large", "effort": -1})).await;
    assert!(
        set.iter()
            .any(|(id, value)| id == "model" && value == "large")
    );
    assert!(
        !set.iter().any(|(id, _)| id == "reasoning_effort"),
        "{set:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_acp_agent_refuses_a_cookie_model_a_name_and_a_value_it_lacks() {
    for (model, expected) in [
        ("small_model", "is a cookie model"),
        ("huge", "takes no model `huge`. Its models: small, large"),
    ] {
        let (text, set) = delegate_to_fixture(serde_json::json!({"model": model})).await;
        assert!(text.contains(expected), "{model}: {text}");
        // Refused before anything started.
        assert!(set.is_empty(), "{set:?}");
    }
}
