//! A session whose agent is deleted (`docs/site/specs/session-setup.md`
//! section 7): it starts no run and shows `agent_missing`, its input waits
//! in its queue, and a pick (for a root) or the agent's return goes on with
//! it. A subagent refuses mail and resumes, and a restart fails its run;
//! crons and webhooks record their fire or event failed.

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

// Subagents.

fn worker_path(fixture: &Fixture) -> std::path::PathBuf {
    fixture
        ._directory
        .path()
        .join(".cookie-agent/agents/worker.md")
}

/// The custom fixture's `worker` subagent.
fn worker(selection: &RunSelection) -> RunSelection {
    RunSelection {
        agent: AgentId::new("worker").unwrap(),
        ..selection.clone()
    }
}

fn held_of(engine: &Engine, session: SessionId) -> Option<Open<HeldReason>> {
    let meta = engine.inner.store.get(session).unwrap().meta.clone();
    engine.inner.store.for_clients(meta).held
}

const DELETED: &str = "test_00000000's agent `worker` was deleted, so it cannot take messages. \
                       Read what it did with `read_subagent_result`, and delegate a new subagent \
                       to go on.";

/// Mail to a subagent whose agent is gone is refused with section 7's
/// message; the user's input to it waits, no pick switches its agent, and
/// the agent coming back runs the input on it.
#[tokio::test]
async fn a_subagent_whose_agent_is_gone_refuses_mail_and_waits_for_it() {
    let (fixture, selection) = custom_fixture();
    let engine = &fixture.engine;
    let root = engine.create_session(selection.clone()).unwrap().session_id;
    let child = super::messaging::tree_session_on(engine, root, root, 1, worker(&selection));
    let written = std::fs::read_to_string(worker_path(&fixture)).unwrap();
    std::fs::remove_file(worker_path(&fixture)).unwrap();
    engine.reload_configuration().await.unwrap();
    assert_eq!(held_of(engine, child), agent_missing("worker"));

    let refused = engine
        .send_agent_message(crate::runtime::messaging::api::AgentMessageInvocation {
            sender_session_id: root,
            sender_run_id: cookie_agent_protocol::RunId::new_v7(),
            sender_tool_call_id: cookie_agent_protocol::ToolCallId::new_v7(),
            recipient_session_id: child,
            body: "go on".into(),
            mode: cookie_agent_protocol::ProducerDeliveryMode::Queue,
        })
        .await
        .unwrap_err();
    assert!(refused.to_string().contains(DELETED), "{refused}");

    let queued = submit(engine, child, "waits").await;
    assert!(
        matches!(queued, SessionSubmitInputResult::Queued { .. }),
        "{queued:?}"
    );
    assert!(
        engine
            .select_model(child, selection.clone(), client())
            .await
            .is_err()
    );
    assert!(engine.inner.store.get(child).unwrap().runs.is_empty());

    write_private_test_file(&worker_path(&fixture), written);
    engine.reload_configuration().await.unwrap();
    let projection = await_projection(engine, child, "the waiting input's run", |projection| {
        !projection.runs.is_empty()
    })
    .await;
    let run = projection.runs.values().next().unwrap();
    assert_eq!(run.client_run_id.as_str(), "waits");
    assert_eq!(run.selection.agent.as_str(), "worker");
    fixture.engine.shutdown().await;
}

/// A `delegate_subagent` that resumes a subagent whose agent is gone is
/// refused with section 7's message, not as an unknown target.
#[tokio::test]
async fn resuming_a_subagent_whose_agent_is_gone_is_refused() {
    let (endpoint, responses, server) = scripted_channel_server(5).await;
    // The parent keeps a second target, so `delegate_subagent` stays offered
    // once `worker` is gone.
    let (fixture, selection) = custom_fixture_with_endpoint_and_primary_agent(
        &endpoint,
        "---\ndescription: Primary\nmode: primary\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions:\n  subagent:\n    worker: allow\n    helper: allow\n---\nTest prompt.\n",
    );
    let engine = &fixture.engine;
    write_private_test_file(
        &worker_path(&fixture).with_file_name("helper.md"),
        "---\ndescription: Helper\nmode: subagent\nmodels: [{ model: \"custom.test/group/model\", variant: base }]\npermissions: {}\n---\nHelp.\n",
    );
    // No titles: their requests would find no response.
    let config = fixture._directory.path().join(".cookie-agent/config.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    write_private_test_file(
        &config,
        format!("{text}\n[session_title]\ngenerate_on_first_turn = false\n"),
    );
    engine.reload_configuration().await.unwrap();
    engine.register_tool_provider(
        crate::ToolLayer::Base,
        std::sync::Arc::new(TestDelegateProvider {
            engine: engine.clone(),
        }),
    );
    let parent = engine.create_session(selection.clone()).unwrap().session_id;
    let send = |matcher: MatchedScriptedResponse| responses.send(matcher).unwrap();
    send(MatchedScriptedResponse::last_message_contains(
        "make a child",
        scripted_tool_body(
            "first",
            "delegate_subagent",
            serde_json::json!({"agent":"worker","description":"Child","prompt":"child task"}),
        ),
    ));
    send(MatchedScriptedResponse::last_message_contains(
        "child task",
        scripted_text_body("child done"),
    ));
    send(MatchedScriptedResponse::last_message_role(
        "tool",
        scripted_text_body("parent done"),
    ));
    let run = |content: &str, key: &str| {
        engine.start_run(
            cookie_agent_protocol::RunStartParams {
                reset_fallback: false,
                session: parent,
                client_run_id: ClientRunId::new(key).unwrap(),
                selection: selection.clone(),
                content: content.into(),
            },
            client(),
        )
    };
    run("make a child", "first").await.unwrap();
    await_projection(engine, parent, "the first parent run", |projection| {
        projection.runs.len() == 1 && projection.status == SessionStatus::Completed
    })
    .await;
    let child = engine.children(parent).unwrap()[0].session_id;
    let handle = engine.get_session(child).unwrap().short_id.unwrap();

    std::fs::remove_file(worker_path(&fixture)).unwrap();
    engine.reload_configuration().await.unwrap();
    send(MatchedScriptedResponse::last_message_contains(
        "resume it",
        scripted_tool_body(
            "again",
            "delegate_subagent",
            serde_json::json!({
                "agent":"worker","description":"Child","prompt":"go on",
                "resume_session_id": handle
            }),
        ),
    ));
    send(MatchedScriptedResponse::last_message_role(
        "tool",
        scripted_text_body("parent gave up"),
    ));
    run("resume it", "second").await.unwrap();
    await_projection(engine, parent, "the second parent run", |projection| {
        projection.runs.len() == 2 && projection.status != SessionStatus::Running
    })
    .await;
    with_watchdog("resume server", server).await.unwrap();
    let error = engine
        .inner
        .store
        .get(parent)
        .unwrap()
        .log
        .events()
        .into_iter()
        .rev()
        .find_map(|event| match event.payload {
            EventPayload::ToolCallTerminated { termination } => termination.error,
            _ => None,
        })
        .expect("the refused call");
    assert_eq!(
        error.message.as_str(),
        DELETED.replace("test_00000000", &handle)
    );
    assert_eq!(engine.children(parent).unwrap().len(), 1);
    fixture.engine.shutdown().await;
}

/// A subagent whose agent is gone when a restart cut off its run ends that
/// run failed, with section 7's message, and its parent gets the report.
#[tokio::test]
async fn a_restart_fails_the_cut_off_run_of_a_subagent_whose_agent_is_gone() {
    let (mut fixture, selection) = custom_fixture();
    let root = fixture
        .engine
        .create_session(selection.clone())
        .unwrap()
        .session_id;
    let child =
        super::messaging::tree_session_on(&fixture.engine, root, root, 1, worker(&selection));
    crash_mid_run(&fixture.engine, root, &selection, false);
    crash_mid_run(&fixture.engine, child, &worker(&selection), false);
    std::fs::remove_file(worker_path(&fixture)).unwrap();
    restart(&mut fixture).await;
    let engine = &fixture.engine;
    engine.reload_configuration().await.unwrap();
    engine.resume(root).await.unwrap();
    assert_eq!(outcomes(engine, child), ["failed"]);
    let failure = engine
        .inner
        .store
        .get(child)
        .unwrap()
        .log
        .events()
        .into_iter()
        .find_map(|event| match event.payload {
            EventPayload::RunFinished {
                outcome: Open::Known(cookie_agent_protocol::RunOutcome::Failed { error, .. }),
            } => Some(error.as_str().to_owned()),
            _ => None,
        })
        .unwrap();
    assert_eq!(failure, DELETED);
    await_projection(engine, root, "the failed subagent's report", |projection| {
        projection.log.events().iter().any(|event| {
            matches!(
                &event.payload,
                EventPayload::ProducerMessageAccepted {
                    producer_owner: cookie_agent_protocol::ProducerOwner::Subagent { session_id },
                    body,
                    ..
                } if *session_id == child && body.as_plain_text().contains("failed")
            )
        })
    })
    .await;
    fixture.engine.shutdown().await;
}

// Crons and webhooks.

/// A cron fire into a session whose agent is gone is recorded failed and
/// counts toward `max_consecutive_failures`; nothing waits in the session.
#[tokio::test]
async fn a_cron_fire_into_a_session_whose_agent_is_gone_fails() {
    use super::crons::{await_job, daily, fire_now, params};
    let fixture = fixture(UNREACHABLE);
    let engine = &fixture.engine;
    set_other(&fixture, true, true).await;
    let session = engine.create_session(other()).unwrap().session_id;
    let mut create = params(
        "Poll.",
        daily(),
        cookie_agent_protocol::CronTarget::Root(session),
    );
    create.max_consecutive_failures = Some(1);
    let job = engine.create_cron(create).await.unwrap();
    set_other(&fixture, false, true).await;
    fire_now(engine, &job.id).await;
    let fired = await_job(engine, &job.id, "the fire", |job| job.history.len() == 1).await;
    let crate::crons::StoredOutcome::Failed { error } = &fired.history[0].outcome else {
        panic!("{:?}", fired.history[0].outcome);
    };
    assert!(error.contains("agent `other` was deleted"), "{error}");
    assert_eq!(fired.consecutive_failures, 1);
    assert!(!fired.enabled);
    let projection = engine.inner.store.get(session).unwrap();
    assert!(projection.runs.is_empty());
    assert!(projection.log.state().producers().messages.is_empty());
    fixture.engine.shutdown().await;
}

/// A webhook event for a session whose agent is gone is recorded failed
/// and counts toward the webhook's failures.
#[tokio::test]
async fn a_webhook_event_for_a_session_whose_agent_is_gone_fails() {
    let fixture = fixture(UNREACHABLE);
    let engine = &fixture.engine;
    set_other(&fixture, true, true).await;
    let session = engine.create_session(other()).unwrap().session_id;
    let mut create = cookie_agent_protocol::WebhookCreateParams::new(
        cookie_agent_protocol::WebhookTarget::Root(session),
    );
    create.max_consecutive_failures = Some(1);
    let webhook = engine.create_webhook(create).await.unwrap().webhook;
    set_other(&fixture, false, true).await;
    let stored = engine.inner.webhooks.webhook(&webhook.id).unwrap();
    let event = engine
        .store_webhook_event(
            &stored,
            crate::WebhookRequest {
                method: "POST".into(),
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: b"{}".to_vec(),
            },
            false,
        )
        .await
        .unwrap();
    engine.pump_webhook(&webhook.id).await;
    let hook = engine.inner.webhooks.webhook(&webhook.id).unwrap();
    let crate::webhooks::store::StoredEventOutcome::Failed { error } =
        &hook.event(&event).unwrap().outcome
    else {
        panic!("{:?}", hook.event(&event).unwrap().outcome);
    };
    assert!(error.contains("agent `other` was deleted"), "{error}");
    assert_eq!(hook.consecutive_failures, 1);
    assert!(!hook.enabled);
    assert!(engine.inner.store.get(session).unwrap().runs.is_empty());
    fixture.engine.shutdown().await;
}
