//! Internal agents retry a transient model failure on the same model, as a
//! model turn does (`[model_retry]`), before falling back to their next one.

use cookie_agent_config::ModelRetryConfig;
use cookie_agent_protocol::{
    ClientRunId, EventPayload, InternalAgentKind, RunStartParams, SessionId, SessionStatus,
};
use tokio_util::sync::CancellationToken;

use crate::runtime::{
    ModelRetrySleepMode,
    internal_agents::{
        InternalAgentExecution, InternalAgentHistoryInput, InternalAgentTextResult,
        internal_text_history,
    },
};

use super::support::*;

/// Runs the title agent on the fixture's two-model chain (`group/model`,
/// then `group/fallback`) against `responses`, after a first model turn
/// whose run owns the agent's events, returning its result and the requests
/// the agent sent.
async fn run_title_agent(
    responses: Vec<RetryModelResponse>,
    retry: ModelRetryConfig,
) -> (
    Fixture,
    SessionId,
    Result<InternalAgentTextResult, crate::EngineError>,
    Vec<String>,
) {
    let mut scripted = vec![RetryModelResponse::Success];
    scripted.extend(responses);
    let (endpoint, captured) = retry_model_server(scripted).await;
    let (fixture, selection) = retry_fixture_with_endpoint(&endpoint, retry).await;
    fixture
        .engine
        .inner
        .test_hooks
        .model_retry_sleep_hook
        .set_mode(ModelRetrySleepMode::Immediate);
    let session = fixture.engine.create_session(selection.clone()).unwrap();
    let run = fixture
        .engine
        .start_run(
            RunStartParams {
                reset_fallback: false,
                session: session.session_id,
                client_run_id: ClientRunId::new("internal-agent-retry").unwrap(),
                selection: selection.clone(),
                content: "own the internal agent".into(),
            },
            cookie_agent_protocol::EventOrigin::new("client:test").unwrap(),
        )
        .await
        .unwrap();
    await_projection(
        &fixture.engine,
        session.session_id,
        "owner run completion",
        |projection| projection.status == SessionStatus::Completed,
    )
    .await;
    let policy = frozen_root_policy(&fixture, &selection);
    let mut internal = fixture
        .engine
        .internal_agent_policy(
            InternalAgentKind::SessionTitle,
            &policy,
            policy.active_suffix(0).first(),
        )
        .expect("title policy");
    internal.models = policy.active_suffix(0).to_vec();
    assert_eq!(internal.models.len(), 2, "both chain models");
    let cancellation = CancellationToken::new();
    let result = fixture
        .engine
        .run_internal_history_agent(
            session.session_id,
            Some(run.run_id),
            InternalAgentKind::SessionTitle,
            &internal,
            InternalAgentHistoryInput {
                accept_permission_rule: false,
                history: internal_text_history("Name the session.".into(), "hello".into()),
                summary_source: "hello".into(),
                tools: Vec::new(),
                reject_non_text: false,
                accept: None,
                stop_on_context_length: false,
            },
            InternalAgentExecution {
                cancellation: &cancellation,
                actor_direct: false,
            },
        )
        .await;
    let mut requests = with_watchdog("captured internal agent requests", captured)
        .await
        .expect("internal agent requests");
    requests.remove(0);
    (fixture, session.session_id, result, requests)
}

fn models(requests: &[String]) -> Vec<String> {
    requests
        .iter()
        .map(|request| request_body(request)["model"].as_str().unwrap().to_owned())
        .collect()
}

fn fallbacks(fixture: &Fixture, session: SessionId) -> usize {
    fixture
        .engine
        .inner
        .store
        .get(session)
        .expect("projection")
        .log
        .events()
        .iter()
        .filter(|event| matches!(event.payload, EventPayload::InternalAgentFallback { .. }))
        .count()
}

#[tokio::test]
async fn a_transient_failure_is_retried_on_the_same_model() {
    let (fixture, session, result, requests) = run_title_agent(
        vec![RetryModelResponse::Status(503), RetryModelResponse::Success],
        ModelRetryConfig {
            backoff_ceiling_ms: 1,
            ..ModelRetryConfig::default()
        },
    )
    .await;
    assert_eq!(
        result.expect("title after a retry").text,
        "fallback success"
    );
    assert_eq!(models(&requests), ["group/model", "group/model"]);
    assert_eq!(fallbacks(&fixture, session), 0);
    fixture.engine.shutdown().await;
}

#[tokio::test]
async fn a_spent_retry_budget_falls_back_to_the_next_model() {
    let (fixture, session, result, requests) = run_title_agent(
        vec![
            RetryModelResponse::Status(500),
            RetryModelResponse::Status(500),
            RetryModelResponse::Success,
        ],
        ModelRetryConfig {
            standard_retries: 1,
            overload_retries: 0,
            backoff_ceiling_ms: 1,
        },
    )
    .await;
    assert_eq!(
        result.expect("title after fallback").text,
        "fallback success"
    );
    assert_eq!(
        models(&requests),
        ["group/model", "group/model", "group/fallback"]
    );
    assert_eq!(fallbacks(&fixture, session), 1);
    fixture.engine.shutdown().await;
}
