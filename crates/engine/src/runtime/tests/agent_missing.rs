//! A root session whose agent is deleted (`docs/site/specs/session-setup.md`
//! section 7): it starts no run and shows `agent_missing`, its input waits
//! in its queue, and a pick or the agent's return goes on with it.

use std::time::Duration;

use cookie_agent_protocol::{
    AgentId, ClientRunId, EventOrigin, EventPayload, HeldReason, InputDelivery, ModelSelection,
    Open, RunSelection, SessionId, SessionStatus, SessionSubmitInputParams,
    SessionSubmitInputResult,
};

use super::restart_recovery::{crash_mid_run, latest_run, outcomes, restart, run_inputs};
use super::support::*;
use crate::Engine;

const PRIMARY: &str = "---\ndescription: Primary\nmode: primary\nmodels:\n  - custom.test/a-model\npermissions: {}\n---\nWork.\n";

/// The agent the tests delete and restore.
const OTHER: &str = "---\ndescription: Other\nmode: primary\nmodels:\n  - custom.test/z-model\npermissions: {}\n---\nOther work.\n";

/// Runs fail at once on the unreachable endpoint, without retrying.
const NO_RETRY: &str =
    "\n[model_retry]\nstandard_retries = 0\noverload_retries = 0\nbackoff_ceiling_ms = 1\n";

const UNREACHABLE: &str = "http://127.0.0.1:9/v1";

fn client() -> EventOrigin {
    EventOrigin::new("client:test").unwrap()
}

fn fixture(endpoint: &str) -> Fixture {
    synthetic_default_fixture_with_config(Some(PRIMARY), endpoint, NO_RETRY).expect("engine")
}

fn selection(agent: &str, model: &str) -> RunSelection {
    RunSelection {
        agent: AgentId::new(agent).unwrap(),
        model: ModelSelection {
            model: model.parse().unwrap(),
            variant: None,
        },
        preset: None,
        acp_runtime: None,
    }
}

fn other() -> RunSelection {
    selection("other", "custom.test/z-model")
}

fn primary() -> RunSelection {
    selection("primary", "custom.test/a-model")
}

fn other_path(fixture: &Fixture) -> std::path::PathBuf {
    fixture
        ._directory
        .path()
        .join(".cookie-agent/agents/other.md")
}

/// Writes or deletes `other`, and reloads the configuration when `reload`.
async fn set_other(fixture: &Fixture, present: bool, reload: bool) {
    if present {
        write_private_test_file(&other_path(fixture), OTHER);
    } else {
        std::fs::remove_file(other_path(fixture)).unwrap();
    }
    if reload {
        fixture.engine.reload_configuration().await.unwrap();
    }
}

/// What the session list shows `session` held by.
fn listed_held(engine: &Engine, session: SessionId) -> Option<Open<HeldReason>> {
    engine
        .list_sessions()
        .into_iter()
        .find(|meta| meta.session_id == session)
        .expect("listed")
        .held
}

fn agent_missing(agent: &str) -> Option<Open<HeldReason>> {
    Some(Open::Known(HeldReason::AgentMissing {
        agent: AgentId::new(agent).unwrap(),
    }))
}

async fn submit(engine: &Engine, session: SessionId, key: &str) -> SessionSubmitInputResult {
    engine
        .submit_input(
            SessionSubmitInputParams {
                session,
                content: "waits for an agent".into(),
                mode: InputDelivery::Steer,
                selection: None,
                client_run_id: ClientRunId::new(key).unwrap(),
                reset_fallback: false,
            },
            client(),
        )
        .await
        .unwrap()
}

/// A root on `other`, with `other` then deleted, and one message submitted
/// to it.
async fn waiting_root(fixture: &Fixture) -> SessionId {
    set_other(fixture, true, true).await;
    let engine = &fixture.engine;
    let session = engine.create_session(other()).unwrap().session_id;
    set_other(fixture, false, true).await;
    assert_eq!(listed_held(engine, session), agent_missing("other"));
    let queued = submit(engine, session, "waits").await;
    assert!(
        matches!(queued, SessionSubmitInputResult::Queued { .. }),
        "{queued:?}"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    let projection = engine.inner.store.get(session).unwrap();
    assert!(projection.runs.is_empty());
    assert_eq!(projection.log.state().queue().entries().len(), 1);
    session
}

/// The run that started from the queued message, once it ended.
async fn queued_run(engine: &Engine, session: SessionId) -> crate::session::RunProjection {
    let projection = await_projection(engine, session, "the queued message's run", |projection| {
        projection.runs.len() == 1 && projection.status != SessionStatus::Running
    })
    .await;
    let run = projection.runs.values().next().unwrap().clone();
    assert_eq!(run.client_run_id.as_str(), "waits");
    assert!(projection.log.state().queue().is_empty());
    run
}

/// A message to a root whose agent is gone waits, even when the session is
/// idle; picking another agent runs it on that agent and clears the hold.
#[tokio::test]
async fn a_root_whose_agent_is_gone_queues_input_until_a_pick_runs_it() {
    let fixture = fixture(UNREACHABLE);
    let engine = &fixture.engine;
    let session = waiting_root(&fixture).await;
    // Choosing the gone agent again is no pick.
    assert!(
        engine
            .select_model(session, other(), client())
            .await
            .is_err()
    );
    assert_eq!(listed_held(engine, session), agent_missing("other"));

    engine
        .select_model(session, primary(), client())
        .await
        .unwrap();
    let run = queued_run(engine, session).await;
    assert_eq!(run.selection.agent.as_str(), "primary");
    // The run fails on the unreachable endpoint; the session no longer
    // waits for an agent.
    assert_ne!(listed_held(engine, session), agent_missing("other"));
    fixture.engine.shutdown().await;
}

/// The agent coming back runs the waiting message on it, with no pick.
#[tokio::test]
async fn a_root_whose_agent_comes_back_runs_its_input_with_no_pick() {
    let fixture = fixture(UNREACHABLE);
    let engine = &fixture.engine;
    let session = waiting_root(&fixture).await;
    set_other(&fixture, true, true).await;
    let run = queued_run(engine, session).await;
    assert_eq!(run.selection.agent.as_str(), "other");
    // The run fails on the unreachable endpoint; the session no longer
    // waits for an agent.
    assert_ne!(listed_held(engine, session), agent_missing("other"));
    fixture.engine.shutdown().await;
}

/// A run its agent's deletion cut off by a restart ends `interrupted` and
/// keeps its inputs; the session shows `agent_missing` over the restart's
/// hold, and a pick runs what the restart carried at once.
#[tokio::test]
async fn a_restart_cut_off_root_whose_agent_is_gone_keeps_its_inputs_for_a_pick() {
    let mut fixture = fixture(UNREACHABLE);
    // The reopened engine loads the configuration the fixture began with,
    // which has no `other`.
    set_other(&fixture, true, true).await;
    let session = fixture.engine.create_session(other()).unwrap().session_id;
    crash_mid_run(&fixture.engine, session, &other(), true);
    set_other(&fixture, false, false).await;
    restart(&mut fixture).await;
    let engine = &fixture.engine;
    engine.resume(session).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(outcomes(engine, session), ["interrupted"]);
    assert_eq!(listed_held(engine, session), agent_missing("other"));
    let state = engine.inner.store.get(session).unwrap().log.state();
    assert!(state.queue().carried());
    assert_eq!(
        crate::runtime::messaging::producers::carried_inputs(&state)
            .into_iter()
            .map(|input| input.content.as_plain_text().into_owned())
            .collect::<Vec<_>>(),
        ["queued behind", "steered in"]
    );

    engine
        .select_model(session, primary(), client())
        .await
        .unwrap();
    await_projection(engine, session, "the carried input's run", |projection| {
        projection.runs.len() == 2 && projection.status != SessionStatus::Running
    })
    .await;
    let run = latest_run(engine, session);
    let projection = engine.inner.store.get(session).unwrap();
    assert_eq!(projection.runs[&run].selection.agent.as_str(), "primary");
    assert_eq!(
        run_inputs(engine, session, run),
        ["notice", "queued behind", "steered in"]
    );
    fixture.engine.shutdown().await;
}

/// A run in progress when its agent is deleted finishes; the session shows
/// `agent_missing` once it has.
#[tokio::test]
async fn a_run_in_progress_finishes_after_its_agent_is_deleted() {
    let (endpoint, responses, captured) = scripted_channel_server(1).await;
    let fixture = fixture(&endpoint);
    let engine = &fixture.engine;
    set_other(&fixture, true, true).await;
    let session = engine.create_session(other()).unwrap().session_id;
    let started = submit(engine, session, "in-progress").await;
    assert!(
        matches!(started, SessionSubmitInputResult::Started { .. }),
        "{started:?}"
    );
    await_projection(engine, session, "the run's model attempt", |projection| {
        projection
            .log
            .events()
            .iter()
            .any(|event| matches!(event.payload, EventPayload::ModelAttemptStarted { .. }))
    })
    .await;
    set_other(&fixture, false, true).await;
    responses
        .send(MatchedScriptedResponse::last_message_contains(
            "waits for an agent",
            scripted_text_body("finished anyway"),
        ))
        .unwrap();
    await_projection(engine, session, "the run's end", |projection| {
        projection.status != SessionStatus::Running && !projection.runs.is_empty()
    })
    .await;
    assert_eq!(outcomes(engine, session), ["completed"]);
    assert_eq!(listed_held(engine, session), agent_missing("other"));
    with_watchdog("in-progress server", captured).await.unwrap();
    fixture.engine.shutdown().await;
}
